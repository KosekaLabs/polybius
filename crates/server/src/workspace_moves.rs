//! A workspace's slug follows its name (see `workspaces::follow_name`), and so do its addresses written out in every
//! workspace's messages, message boxes and agents' memories (`?w=<slug>`, wherever the field is in their query), in
//! Polybius's own links only (relative, or at the server's own address), never in code nor in another site's address
//! (see `slugs::Readdress`): the same way a channel's links follow its slug (`slugs`).
//!
//! **The journal.** The move is written in the accounts' `workspace_moves` in the same transaction as the workspace's
//! new slug, with when, so that only what was written before it follows it, and removed once its addresses followed in
//! every workspace served; a move a stop or a failure cut short is finished later. In each workspace, how far it went
//! (`workspace_links_done`, by the move): its messages, up to the newest there was as they began, by parts of
//! `slugs::PART`, each in a transaction of its own that says how far they went and how many followed; then its message
//! boxes, in the transaction that ends the messages; then its agents' memories, up to the newest as they began, by parts
//! too. So every part is safe to take again: none is ever taken twice, and what it did is never lost. A message's edit
//! and a memory's are Polybius's, kept in their histories (`message_edits::rewrite`, `memory::rewrite_by_polybius`),
//! and leave them as old as their authors' texts: a message or memory its author changed since the move is left as it
//! is.
//!
//! The moves are taken in order, one round at a time (`Moves`), outside every workspace's writes: in each workspace,
//! a move waits for those before it, so that addresses follow the moves in order (a workspace renamed twice, or two
//! that swap their slugs). A step that fails is said in the workspace's error log and stays in the journal, tried again
//! at each start and by a round of its own, a minute after its failure, then twice as long each time, an hour at most,
//! until it passes; the moves after it go on in the other workspaces meanwhile. Once a move followed everywhere, the
//! renamed workspace's log says so. While its addresses have not all followed, a channel's move in that workspace also
//! follows the addresses naming it by its slug before (`slugs::Rewrite::formerly`).

use std::{
    collections::HashSet,
    sync::{Arc, atomic::AtomicU32},
};

use polybius_protocol::Id;

use crate::{
    AppState,
    db::Db,
    error::ApiResult,
    slugs::{Readdress, part_end},
    workspaces::Installation,
};

/// How long a round waits after one that failed, at first, and at most (see `rearm`).
const BACKOFF: u64 = 60_000;
const PATIENCE: u64 = 3_600_000;

/// What follows the moves: one round at a time (`gate`), each through every move the journal holds (see `round`);
/// `pending` counts the rounds asked for and not over, `failures` the rounds in a row that did not go through, and
/// `timer` is the round to come after a failure.
pub struct Moves {
    gate: tokio::sync::Mutex<()>,
    pending: tokio::sync::watch::Sender<usize>,
    failures: AtomicU32,
    timer: std::sync::Mutex<Option<tokio::task::AbortHandle>>,
}

impl Default for Moves {
    fn default() -> Self {
        Moves {
            gate: tokio::sync::Mutex::default(),
            pending: tokio::sync::watch::channel(0).0,
            failures: AtomicU32::new(0),
            timer: std::sync::Mutex::default(),
        }
    }
}

/// A workspace's move in the journal.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Move {
    id: i64,
    workspace: Id,
    from: String,
    to: String,
    /// When it was written: what was written after it does not follow it.
    created_at: i64,
}

/// Every move in the journal, oldest first.
async fn journaled(accounts: &Db) -> turso::Result<Vec<Move>> {
    let conn = accounts.conn().await;
    let sql = "SELECT id, workspace_id, from_slug, to_slug, created_at FROM workspace_moves ORDER BY id";
    let mut rows = conn.query(sql, ()).await?;
    let mut found = Vec::new();
    while let Some(row) = rows.next().await? {
        let (id, workspace, from, to, created_at) = (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?);
        found.push(Move { id, workspace, from, to, created_at });
    }
    Ok(found)
}

/// Writes the workspace `workspace`'s move from the slug `from` to `to` in the journal, on `conn` (the accounts'), in
/// the transaction its new slug is written in. Its number is never one a move had before, even one done and gone: a
/// workspace may keep how far that one went a while (see `done`).
pub(crate) async fn journal(conn: &turso::Connection, workspace: Id, from: &str, to: &str) -> turso::Result<()> {
    let at = crate::db::now();
    let mut rows = conn.query("SELECT COALESCE(MAX(id), 0) + 1 FROM workspace_moves", ()).await?;
    let next: i64 = match rows.next().await? {
        Some(row) => row.get(0)?,
        None => 1,
    };
    drop(rows);
    let sql = "INSERT INTO workspace_moves (id, workspace_id, from_slug, to_slug, created_at) VALUES (?1, ?2, ?3, ?4, ?5)";
    conn.execute(sql, (next.max(at), workspace, from, to, at)).await?;
    Ok(())
}

/// The slugs the workspace `workspace` gave up whose addresses have not all followed yet (see `slugs::Rewrite::formerly`).
pub(crate) async fn formerly(accounts: &Db, workspace: Id) -> Vec<String> {
    match journaled(accounts).await {
        Ok(all) => all.into_iter().filter(|m| m.workspace == workspace).map(|m| m.from).collect(),
        Err(e) => {
            tracing::warn!("Could not read the workspaces' moves under way: {e}");
            Vec::new()
        }
    }
}

/// Starts a round of what follows the moves (see `Moves`), after the rounds under way.
pub fn spawn(install: &Arc<Installation>) {
    /// A round asked for, counted until it is over (or dropped).
    struct Pending(Arc<Installation>);
    impl Drop for Pending {
        fn drop(&mut self) {
            self.0.moves.pending.send_modify(|n| *n = n.saturating_sub(1));
        }
    }
    install.moves.pending.send_modify(|n| *n += 1);
    let pending = Pending(install.clone());
    let install = install.clone();
    tokio::spawn(async move {
        let _pending = pending;
        let through = {
            let _one = install.moves.gate.lock().await;
            round(&install).await
        };
        rearm(&install, through);
    });
}

/// Sets the round to come after one that did not go through (`through`): `BACKOFF` after the first failure in a row,
/// twice as long after each one more, `PATIENCE` at most. None once a round went through.
fn rearm(install: &Arc<Installation>, through: bool) {
    use std::sync::atomic::Ordering;
    let mut timer = install.moves.timer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(before) = timer.take() {
        before.abort();
    }
    if through {
        install.moves.failures.store(0, Ordering::Relaxed);
        return;
    }
    let failures = install.moves.failures.fetch_add(1, Ordering::Relaxed).min(16);
    let wait = std::time::Duration::from_millis(BACKOFF.saturating_mul(1 << failures).min(PATIENCE));
    let next = install.clone();
    let round = tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        spawn(&next);
    });
    *timer = Some(round.abort_handle());
}

/// Waits until no round of what follows the moves is asked for or under way.
#[cfg(test)]
pub async fn idle(install: &Installation) {
    let mut pending = install.moves.pending.subscribe();
    let _ = pending.wait_for(|n| *n == 0).await;
}

/// Takes every move in the journal through every workspace served, oldest first, each workspace's part once (see
/// `follow_in`). One that fails in a workspace is said in its error log, and the moves after it leave that workspace
/// alone in this round, so that addresses follow the moves in order; a move that followed everywhere leaves the
/// journal, and its workspace's log says so. Answers whether the round went through.
async fn round(install: &Arc<Installation>) -> bool {
    let moves = match journaled(&install.accounts).await {
        Ok(moves) => moves,
        Err(e) => {
            tracing::error!("Could not read the workspaces' moves under way: {e}");
            return false;
        }
    };
    let served = install.all();
    let mut blocked: HashSet<Id> = HashSet::new();
    for m in &moves {
        let Some(origin) = served.first() else { break };
        let readdress = Readdress::new(&m.from, &m.to, &origin.public_origin);
        let mut followed = (0, 0);
        for other in &served {
            if blocked.contains(&other.workspace.id) {
                continue;
            }
            match follow_in(other, m, &readdress).await {
                Ok((messages, memories)) => followed = (followed.0 + messages, followed.1 + memories),
                Err(e) => {
                    let text = format!(
                        "Could not bring the addresses written out to the workspace now called {} (formerly {}) in line \
                         with its new short name in the messages and memories of this workspace ({e}): tried again later, \
                         and at the next start.",
                        m.to, m.from
                    );
                    tracing::error!("{text}");
                    let entry = crate::logbook::Entry::new(crate::logbook::kind::ERROR, "Polybius", text);
                    crate::logbook::write_workspace(other, entry).await;
                    blocked.insert(other.workspace.id);
                }
            }
        }
        if served.iter().any(|other| blocked.contains(&other.workspace.id)) {
            continue;
        }
        if let Err(e) = done(install, &served, m).await {
            tracing::error!("Could not clear the move of the workspace {} done: {e:?}", m.to);
            return false;
        }
        if let Some(renamed) = served.iter().find(|s| s.workspace.id == m.workspace) {
            let text = format!(
                "Renamed the workspace's short name from {} to {}: the addresses written out to it followed in {} messages \
                 and {} agents' memories.",
                m.from, m.to, followed.0, followed.1
            );
            let entry = crate::logbook::Entry::new(crate::logbook::kind::SETTINGS, "Polybius", text);
            crate::logbook::write_workspace(renamed, entry).await;
        }
    }
    blocked.is_empty()
}

/// A move that followed everywhere leaves the journal, then each workspace's record of how far it went (one a stop left
/// behind goes at the next round that finishes a move).
async fn done(install: &Installation, served: &[AppState], m: &Move) -> ApiResult<()> {
    install.accounts.conn().await.execute("DELETE FROM workspace_moves WHERE id = ?1", [m.id]).await?;
    let left = journaled(&install.accounts).await?;
    for other in served {
        let conn = other.db.conn().await;
        let mut rows = conn.query("SELECT move_id FROM workspace_links_done", ()).await?;
        let mut gone = Vec::new();
        while let Some(row) = rows.next().await? {
            let id: i64 = row.get(0)?;
            if !left.iter().any(|m| m.id == id) {
                gone.push(id);
            }
        }
        drop(rows);
        for id in gone {
            conn.execute("DELETE FROM workspace_links_done WHERE move_id = ?1", [id]).await?;
        }
    }
    Ok(())
}

/// SQL that holds when one of the needles, from the parameter `?{from}` on (`count` of them), is in the lower case of
/// one of `columns`.
fn having(columns: &[&str], from: usize, count: usize) -> String {
    let each = |k: usize| columns.iter().map(move |column| format!("instr(lower({column}), ?{}) > 0", from + k));
    (0..count).flat_map(each).collect::<Vec<_>>().join(" OR ")
}

/// How far a move went in a workspace (see `workspace_links_done`).
struct Progress {
    upto: i64,
    cursor: i64,
    memories_upto: i64,
    memories_cursor: i64,
    messages: i64,
    memories: i64,
    stage: i64,
}

/// In the workspace `other`, the messages, message boxes and agents' memories written before the move `m` (and not
/// changed since by their authors) follow it, as `readdress` says, unless they did already: by parts, each in a
/// transaction of its own that says how far they went (see the module's notes). Each message's people are told of it.
/// Answers how many messages (message boxes among them) and memories followed, then or before.
async fn follow_in(other: &AppState, m: &Move, readdress: &Readdress) -> ApiResult<(i64, i64)> {
    let needles: Vec<turso::Value> = readdress.needles().into_iter().map(turso::Value::from).collect();
    loop {
        let mut told = Vec::new();
        let conn = other.db.conn().await;
        conn.execute("BEGIN", ()).await?;
        let step = async {
            let newest = async |table: &str| -> turso::Result<i64> {
                let mut rows = conn.query(&format!("SELECT COALESCE(MAX(id), 0) FROM {table}"), ()).await?;
                Ok(match rows.next().await? {
                    Some(row) => row.get(0)?,
                    None => 0,
                })
            };
            let sql = "SELECT upto, cursor, memories_upto, memories_cursor, messages, memories, stage
                       FROM workspace_links_done WHERE move_id = ?1";
            let mut rows = conn.query(sql, [m.id]).await?;
            let found = match rows.next().await? {
                Some(row) => Some(Progress {
                    upto: row.get(0)?,
                    cursor: row.get(1)?,
                    memories_upto: row.get(2)?,
                    memories_cursor: row.get(3)?,
                    messages: row.get(4)?,
                    memories: row.get(5)?,
                    stage: row.get(6)?,
                }),
                None => None,
            };
            drop(rows);
            let mut p = match found {
                Some(p) => p,
                None => {
                    let (upto, memories_upto) = (newest("messages").await?, newest("memories").await?);
                    let sql = "INSERT INTO workspace_links_done (move_id, upto, memories_upto) VALUES (?1, ?2, ?3)";
                    conn.execute(sql, (m.id, upto, memories_upto)).await?;
                    Progress { upto, cursor: 0, memories_upto, memories_cursor: 0, messages: 0, memories: 0, stage: 0 }
                }
            };
            let at = crate::db::now();
            match p.stage {
                0 => {
                    let end = part_end(&conn, "messages", p.cursor, p.upto).await?;
                    if p.cursor < end {
                        let sql = format!(
                            "SELECT id, body FROM messages WHERE id > ?1 AND id <= ?2 AND created_at <= ?3
                             AND (edited_at IS NULL OR edited_at < ?3) AND ({})",
                            having(&["body"], 4, needles.len())
                        );
                        let mut values: Vec<turso::Value> = vec![p.cursor.into(), end.into(), m.created_at.into()];
                        values.extend(needles.iter().cloned());
                        let mut rows = conn.query(&sql, turso::params_from_iter(values)).await?;
                        let mut found: Vec<(Id, String)> = Vec::new();
                        while let Some(row) = rows.next().await? {
                            found.push((row.get(0)?, row.get(1)?));
                        }
                        drop(rows);
                        for (id, body) in found {
                            let Some(after) = readdress.apply(&body) else { continue };
                            crate::message_edits::rewrite(&conn, id, &after, at).await?;
                            p.messages += 1;
                            told.push(id);
                        }
                    }
                    p.cursor = end;
                    if end >= p.upto {
                        let sql = format!(
                            "SELECT user_id, channel_id, thread_root, body FROM drafts WHERE updated_at < ?1 AND ({})",
                            having(&["body"], 2, needles.len())
                        );
                        let mut values: Vec<turso::Value> = vec![m.created_at.into()];
                        values.extend(needles.iter().cloned());
                        let mut rows = conn.query(&sql, turso::params_from_iter(values)).await?;
                        let mut drafts: Vec<(Id, Id, Id, String)> = Vec::new();
                        while let Some(row) = rows.next().await? {
                            drafts.push((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?));
                        }
                        drop(rows);
                        for (user, channel, thread, body) in drafts {
                            let Some(body) = readdress.apply(&body) else { continue };
                            conn.execute(
                                "UPDATE drafts SET body = ?1 WHERE user_id = ?2 AND channel_id = ?3 AND thread_root = ?4",
                                (body.as_str(), user, channel, thread),
                            )
                            .await?;
                            p.messages += 1;
                        }
                        p.stage = 1;
                    }
                }
                1 => {
                    let end = part_end(&conn, "memories", p.memories_cursor, p.memories_upto).await?;
                    if p.memories_cursor < end {
                        let sql = format!(
                            "SELECT id, text, COALESCE(summary, '') FROM memories
                             WHERE id > ?1 AND id <= ?2 AND updated_at < ?3 AND status != 'forgotten' AND ({})",
                            having(&["text", "COALESCE(summary, '')"], 4, needles.len())
                        );
                        let mut values: Vec<turso::Value> = vec![p.memories_cursor.into(), end.into(), m.created_at.into()];
                        values.extend(needles.iter().cloned());
                        let mut rows = conn.query(&sql, turso::params_from_iter(values)).await?;
                        let mut found: Vec<(Id, String, String)> = Vec::new();
                        while let Some(row) = rows.next().await? {
                            found.push((row.get(0)?, row.get(1)?, row.get(2)?));
                        }
                        drop(rows);
                        for (id, text, summary) in found {
                            let (new_text, new_summary) = (readdress.apply(&text), readdress.apply(&summary));
                            if new_text.is_none() && new_summary.is_none() {
                                continue;
                            }
                            let (text, summary) = (new_text.unwrap_or(text), new_summary.unwrap_or(summary));
                            let why = "Its links followed a renamed workspace.";
                            crate::memory::rewrite_by_polybius(&conn, id, &text, &summary, at, why).await?;
                            p.memories += 1;
                        }
                    }
                    p.memories_cursor = end;
                    if end >= p.memories_upto {
                        p.stage = 2;
                    }
                }
                _ => {}
            }
            conn.execute(
                "UPDATE workspace_links_done SET cursor = ?2, memories_cursor = ?3, messages = ?4, memories = ?5, stage = ?6
                 WHERE move_id = ?1",
                (m.id, p.cursor, p.memories_cursor, p.messages, p.memories, p.stage),
            )
            .await?;
            #[cfg(test)]
            tests::crash_after_part(m.id)?;
            Ok::<_, turso::Error>(p)
        }
        .await;
        let p = crate::slugs::finish(&conn, step).await?;
        drop(conn);
        for id in told {
            let _ = crate::chat::retell(other, id).await;
        }
        if p.stage >= 2 {
            return Ok((p.messages, p.memories));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The moves whose next part fails, as a crash would leave it (taken back whole), once each time listed.
    static CRASH: std::sync::Mutex<Vec<i64>> = std::sync::Mutex::new(Vec::new());

    pub(super) fn crash_after_part(id: i64) -> turso::Result<()> {
        let mut listed = CRASH.lock().unwrap();
        match listed.iter().position(|m| *m == id) {
            Some(k) => {
                listed.remove(k);
                Err(turso::Error::Error("A crash, as a test asks.".into()))
            }
            None => Ok(()),
        }
    }

    /// The move under way of the workspace `workspace`, in the journal.
    async fn under_way(install: &Installation, workspace: Id) -> Vec<i64> {
        journaled(&install.accounts).await.unwrap().into_iter().filter(|m| m.workspace == workspace).map(|m| m.id).collect()
    }

    async fn post(state: &AppState, author: Id, body: &str, at: i64) -> Id {
        let conn = state.db.conn().await;
        let sql = "INSERT INTO messages (channel_id, author_id, body, created_at) VALUES (1, ?1, ?2, ?3)";
        conn.execute(sql, (author, body, at)).await.unwrap();
        conn.last_insert_rowid()
    }

    async fn body(state: &AppState, id: Id) -> String {
        let conn = state.db.conn().await;
        let mut rows = conn.query("SELECT body FROM messages WHERE id = ?1", [id]).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    /// A workspace's addresses follow its new slug wherever their `w` field is, in Polybius's own links only, never in
    /// code nor in another site's address.
    #[test]
    fn addresses_follow_in_any_place_of_their_query_and_only_polybius_s_own() {
        let origin = "https://chat.example.com";
        let readdress = Readdress::new("second", "atlas", origin);
        let followed = [
            ("?w=second&c=lab", "?w=atlas&c=lab"),
            ("/?c=lab&w=second", "/?c=lab&w=atlas"),
            ("/?c=lab&amp;w=second&amp;file=a", "/?c=lab&amp;w=atlas&amp;file=a"),
            ("See /?w=second.", "See /?w=atlas."),
            ("https://chat.example.com/?m=12&w=Second", "https://chat.example.com/?m=12&w=atlas"),
            ("https://chat.example.com?w=second", "https://chat.example.com?w=atlas"),
            ("(/?w=second&c=a) and [x](/?file=b&w=second)", "(/?w=atlas&c=a) and [x](/?file=b&w=atlas)"),
        ];
        for (text, after) in followed {
            assert_eq!(readdress.apply(text).as_deref(), Some(after), "{text}");
        }
        let left = [
            "?w=secondary&c=lab",
            "https://example.com/?w=second&c=lab",
            "https://other.example.com/?c=lab&w=second",
            "x/?w=second /files?w=second",
            "`/?w=second&c=lab`",
            "```\n/?c=lab&w=second\n```",
            "    /?w=second",
            "?ww=second ?w=second-2",
        ];
        for text in left {
            assert_eq!(readdress.apply(text), None, "{text}");
        }
        let mixed = "Code `?w=second` and /?w=second and https://example.com/?w=second.";
        assert_eq!(
            readdress.apply(mixed).as_deref(),
            Some("Code `?w=second` and /?w=atlas and https://example.com/?w=second.")
        );
    }

    /// A rename cut short by a crash, or failing, stays in the journal and is finished by a later round, each part once:
    /// the messages (by parts), the message boxes and the memories; then it leaves the journal and the workspace's log
    /// says so.
    #[tokio::test]
    async fn a_rename_cut_short_is_finished_later_each_part_once() {
        let two = crate::workspaces::tests::two("moves-crash").await;
        let (first, second) = (&two.first, &two.second);
        let origin = first.public_origin.clone();
        let ids = [
            post(first, two.ada.id, "Read /?w=second&c=lab&file=a", 0).await,
            post(first, two.ada.id, "`?w=second` stays", 0).await,
            post(first, two.ada.id, &format!("{origin}/?c=lab&w=second and https://example.com/?w=second"), 0).await,
            post(first, two.ada.id, "Plain.", 0).await,
            post(first, two.ada.id, "Last: ?w=second", 0).await,
        ];
        {
            let conn = first.db.conn().await;
            conn.execute(
                "INSERT INTO memories (agent_id, kind, key, text, audience, status, created_at, updated_at)
                 VALUES (?1, 'fact', 'lab', 'The lab: ?file=a&w=second', 'agent', 'active', 5, 5)",
                [two.ada.id],
            )
            .await
            .unwrap();
            conn.execute(
                "INSERT INTO drafts (user_id, channel_id, thread_root, body, started_at, updated_at)
                 VALUES (?1, 1, 0, '/?w=second', 0, 0)",
                [two.ada.id],
            )
            .await
            .unwrap();
        }
        // Renamed, its round held back: the move is in the journal.
        let held = two.install.moves.gate.lock().await;
        assert_eq!(crate::workspaces::follow_name(second, "Atlas").await.unwrap().as_deref(), Some("atlas"));
        let id = under_way(&two.install, second.workspace.id).await[0];
        // Its first round crashes after a part: taken back whole, and tried again.
        CRASH.lock().unwrap().push(id);
        drop(held);
        idle(&two.install).await;
        assert_eq!(under_way(&two.install, second.workspace.id).await, [id]);
        assert_eq!(body(first, ids[0]).await, "Read /?w=second&c=lab&file=a");
        // The next round finishes it, each part once.
        spawn(&two.install);
        idle(&two.install).await;
        assert!(under_way(&two.install, second.workspace.id).await.is_empty());
        let bodies = [
            "Read /?w=atlas&c=lab&file=a".to_owned(),
            "`?w=second` stays".to_owned(),
            format!("{origin}/?c=lab&w=atlas and https://example.com/?w=second"),
            "Plain.".to_owned(),
            "Last: ?w=atlas".to_owned(),
        ];
        for (id, expected) in ids.iter().zip(&bodies) {
            assert_eq!(&body(first, *id).await, expected);
        }
        let message = crate::chat::message_by_id(&first.db, ids[0]).await.unwrap().unwrap();
        assert_eq!((message.edited_at, message.rewritten_at.is_some(), message.edits), (None, true, 1));
        let conn = first.db.conn().await;
        let mut rows = conn.query("SELECT text, updated_at, by_polybius FROM memories WHERE key = 'lab'", ()).await.unwrap();
        let row = rows.next().await.unwrap().unwrap();
        let memory: (String, i64, i64) = (row.get(0).unwrap(), row.get(1).unwrap(), row.get(2).unwrap());
        assert_eq!(memory, ("The lab: ?file=a&w=atlas".to_owned(), 5, 1));
        drop(rows);
        let mut rows = conn.query("SELECT body FROM drafts", ()).await.unwrap();
        assert_eq!(rows.next().await.unwrap().unwrap().get::<String>(0).unwrap(), "/?w=atlas");
        drop(rows);
        let mut rows = conn.query("SELECT COUNT(*) FROM workspace_links_done", ()).await.unwrap();
        assert_eq!(rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(), 0);
        drop(rows);
        drop(conn);
        let kinds = [crate::logbook::kind::SETTINGS.to_owned()];
        let span = crate::logbook::Span { from: 0, to: i64::MAX, kinds: &kinds, last: 10 };
        let logged = crate::logbook::read(second, &crate::logbook::Book::Workspace, &span, |_| true).await;
        assert_eq!(
            logged.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(),
            ["Renamed the workspace's short name from second to atlas: the addresses written out to it followed in 4 \
              messages and 1 agents' memories."]
        );
    }

    /// Two renames before a round follow in order: an address follows the first, then the second.
    #[tokio::test]
    async fn two_renames_follow_in_order() {
        let two = crate::workspaces::tests::two("moves-order").await;
        let (first, second) = (&two.first, &two.second);
        let posted = post(first, two.ada.id, "/?w=second&c=lab", 0).await;
        let held = two.install.moves.gate.lock().await;
        crate::workspaces::follow_name(second, "Atlas").await.unwrap();
        crate::workspaces::follow_name(second, "Beacon").await.unwrap();
        assert_eq!(under_way(&two.install, second.workspace.id).await.len(), 2);
        drop(held);
        idle(&two.install).await;
        assert_eq!(body(first, posted).await, "/?w=beacon&c=lab");
        assert!(under_way(&two.install, second.workspace.id).await.is_empty());
    }
}
