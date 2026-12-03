//! The step of `db::MIGRATIONS` that gives messages and files identifiers in place of numbers (see `renumber`): a
//! message's, a thread's (its first message's), an agent's request's (named by its first card, a message too) and a
//! file's. As it is frozen with its step, nothing outside it uses it.
//!
//! Before the tables are made again, each message's moment is made its place in the order messages were posted in
//! (`in_order`): no two share one, those of one moment ordered by their numbers. What compared message numbers (a read mark, how far an agent's session read, how far a conversion went) gets that
//! position instead (`positions`). Then the texts that name a message or a file by its number say its identifier
//! (`texts`): a file's mark in a message (in every version of its history too), and a link to a message.

use std::collections::HashMap;
use std::sync::LazyLock;

use polybius_protocol::{Id, Kind};
use regex::{Captures, Regex};

use super::{Column, column, rebuild, record};
use crate::message_edits::delta;

const M: Kind = Kind::Message;
const F: Kind = Kind::Attachment;

/// Every column that names a message or a file by its number.
const COLUMNS: &[Column] = &[
    column("messages", "id", M),
    column("messages", "thread_root", M),
    column("messages", "via_asked_thread", M),
    column("attachments", "id", F),
    column("attachments", "message_id", M),
    column("voice_positions", "attachment_id", F),
    column("file_fetches", "attachment_id", F),
    column("pull_requests", "message_id", M),
    column("line_comments", "message_id", M),
    column("message_edits", "message_id", M),
    column("reads", "thread_root", M),
    column("reads", "message_id", M),
    column("drafts", "thread_root", M),
    column("agent_sessions", "thread_root", M),
    column("agent_sessions", "seen", M),
    column("agent_requests", "message_id", M),
    column("agent_requests", "request_id", M),
    column("agent_requests", "asked_thread", M),
    column("instructions_proposals", "request_id", M),
    column("agent_posts", "message_id", M),
    column("agent_pending", "message_id", M),
    column("agent_pending", "thread_root", M),
    column("agent_answered", "message_id", M),
    column("agent_answered", "thread_root", M),
    column("agent_branches", "place_thread", M),
    column("agent_notices", "thread_root", M),
    column("agent_notices", "request_id", M),
    column("agent_grants", "request_id", M),
    column("agent_grants", "thread_root", M),
    column("agent_usage", "thread_root", M),
    column("agent_under_way", "thread_root", M),
    column("agent_jobs", "thread_root", M),
    column("agent_jobs", "request_id", M),
    column("memories", "source_thread", M),
    column("memories", "source_message", M),
    column("tasks", "message_id", M),
    column("tasks", "patch_agreed", M),
];

/// The step's statements, once its Rust has made the tables again: the messages' indexes follow their order, kept by
/// their moments, not their identifiers.
pub(crate) const SQL: &str = "
    DROP INDEX IF EXISTS messages_by_channel;
    DROP INDEX IF EXISTS messages_by_thread;
    DROP INDEX IF EXISTS messages_by_author;
    CREATE INDEX messages_in_order ON messages(channel_id, thread_root, created_at);
    CREATE INDEX messages_by_thread ON messages(thread_root, created_at);
    CREATE INDEX messages_by_author ON messages(author_id, created_at);
    CREATE UNIQUE INDEX messages_by_moment ON messages(created_at);
";

/// What the step makes in Rust, in its transaction (see the module's words).
pub(crate) fn prepare(conn: &turso::Connection) -> std::pin::Pin<Box<dyn Future<Output = turso::Result<()>> + Send + '_>> {
    Box::pin(async move {
        in_order(conn).await?;
        positions(conn).await?;
        texts(conn).await?;
        copies_noted(conn).await?;
        // (The sessions kept through a restart name their places by number: none is taken back across this step, whose
        // tools changed anyway, and each one's work goes on in a new session. The places' own kept sessions were read
        // by no version since one session went on everywhere.)
        conn.execute("DELETE FROM agent_kept_session", ()).await?;
        conn.execute("DROP TABLE IF EXISTS agent_kept_sessions", ()).await?;
        record(conn, COLUMNS).await?;
        let mut tables: Vec<&str> = COLUMNS.iter().map(|c| c.table).collect();
        tables.sort_unstable();
        tables.dedup();
        for table in tables {
            rebuild(conn, table, COLUMNS).await?;
        }
        Ok(())
    })
}

/// Each message's moment its place in the order messages were posted in: by their moments, those of the same moment by
/// their numbers, each moved forward a millisecond where it shared one with the one before it, so that no two share
/// one and each keeps the moment it shows, or one a few milliseconds later; never at 0 or before, the place before
/// every message (`chat::BEFORE_EVERY`), nor later than now (a clock set wrong once would otherwise put every message
/// posted since after its moment, a new message being placed after the newest: see `chat::insert_message`).
///
/// (By moments rather than numbers: each keeps the moment it shows. Where the two orders disagree, a clock stepped
/// back, a few messages show in another order, and what compared numbers takes the newest moment of those numbered up
/// to it: see `position_of`.)
async fn in_order(conn: &turso::Connection) -> turso::Result<()> {
    let now = crate::db::now();
    let mut moved = Vec::new();
    let mut rows = conn.query("SELECT id, created_at FROM messages ORDER BY MIN(created_at, ?1), id", [now]).await?;
    let mut last = 0_i64;
    while let Some(row) = rows.next().await? {
        let (id, at) = (row.get::<i64>(0)?, row.get::<i64>(1)?);
        let placed = at.min(now).max(last.saturating_add(1));
        if placed != at {
            moved.push((id, placed));
        }
        last = placed;
    }
    drop(rows);
    for (id, at) in moved {
        conn.execute("UPDATE messages SET created_at = ?2 WHERE id = ?1", (id, at)).await?;
    }
    Ok(())
}

/// The position (see `in_order`) of the message numbered by `column` (in SQL): the newest moment of the messages
/// numbered up to it (0: none), so that every message a comparison of numbers counted as up to it still is (a read
/// one is never new again).
fn position_of(column: &str) -> String {
    format!("COALESCE((SELECT MAX(created_at) FROM messages WHERE id <= {column}), 0)")
}

/// What compared message numbers compares positions: a read mark (`reads.upto_at`), how far an agent's session read
/// in a place (`agent_sessions.seen_upto`), how far a step of a renamed channel's links went through a workspace's
/// messages, and how far the conversion of the histories went.
async fn positions(conn: &turso::Connection) -> turso::Result<()> {
    conn.execute("ALTER TABLE reads ADD COLUMN upto_at INTEGER NOT NULL DEFAULT 0", ()).await?;
    conn.execute(&format!("UPDATE reads SET upto_at = {}", position_of("reads.message_id")), ()).await?;
    conn.execute("ALTER TABLE agent_sessions ADD COLUMN seen_upto INTEGER NOT NULL DEFAULT 0", ()).await?;
    conn.execute(&format!("UPDATE agent_sessions SET seen_upto = {}", position_of("agent_sessions.seen")), ()).await?;
    for table in ["slug_links_done", "workspace_links_done"] {
        // (What it stops at: every message it would have gone through, and maybe a few more. How far it went: back to
        // the start, before every message, where `in_order` places none, as a message's links followed already are
        // left as they are, and one skipped would never follow.)
        let to = position_of(&format!("{table}.upto"));
        conn.execute(&format!("UPDATE {table} SET upto = {to} WHERE upto <> 0"), ()).await?;
        conn.execute(&format!("UPDATE {table} SET cursor = 0"), ()).await?;
    }
    let through = "message_edits_by_id_through";
    let to = position_of("CAST(value AS INTEGER)");
    conn.execute(&format!("UPDATE settings SET value = CAST({to} AS TEXT) WHERE key = ?1"), [through]).await?;
    Ok(())
}

/// What notes for whom a session's own copy works names that session's place by its thread's identifier, not its
/// number (`agent_copy_for:<channel>@<channel>-<thread>`, see `work::asked_for_key`), as the copies' folders are
/// named once the server starts (see `layout::name_copies_by_identifier`).
async fn copies_noted(conn: &turso::Connection) -> turso::Result<()> {
    let mut renamed = Vec::new();
    let mut rows = conn.query("SELECT key FROM settings WHERE key LIKE 'agent_copy_for:%@%'", ()).await?;
    while let Some(row) = rows.next().await? {
        let key = row.get::<String>(0)?;
        if let Some(new) = crate::layout::place_named_by_identifier(&key) {
            renamed.push((key, new));
        }
    }
    drop(rows);
    for (key, new) in renamed {
        conn.execute("UPDATE OR REPLACE settings SET key = ?2 WHERE key = ?1", (key, new)).await?;
    }
    Ok(())
}

/// A file's mark as messages had it, its number in digits (`\u{FFFC}42\u{FFFC}`).
static OLD_MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new("\u{FFFC}([0-9]{1,18})\u{FFFC}").expect("a valid pattern"));

/// A link to a message, relative to the server (`/?m=42`, `?w=team&m=42`, `/?w=team&amp;m=42`): what names it, its
/// number. One to another server is no link of this one.
static OLD_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(^|[\s(<\[\x22'])(/?\?(?:[^\s#()<>\[\]\x22']*?&(?:amp;)?)?m=)([0-9]{1,18})\b")
        .expect("a valid pattern")
});

/// `text` with each file's mark and each link to a message naming its identifier (see the module's words).
pub(crate) fn renamed(text: &str) -> String {
    let marked = OLD_MARK.replace_all(text, |c: &Captures| match c[1].parse::<i64>() {
        Ok(n) if n > 0 => polybius_protocol::marks::mark(Id::of_number(F, n)),
        _ => c[0].to_owned(),
    });
    OLD_LINK
        .replace_all(&marked, |c: &Captures| match c[3].parse::<i64>() {
            Ok(n) => format!("{}{}{}", &c[1], &c[2], Id::of_number(M, n)),
            Err(_) => c[0].to_owned(),
        })
        .into_owned()
}

/// The texts that name a message or a file by its number, naming its identifier: messages and every version of their
/// histories, memories and their earlier texts, tasks, proposed instructions and requests' words; and the files of the
/// drafts, by their identifiers.
async fn texts(conn: &turso::Connection) -> turso::Result<()> {
    let fields: &[(&str, &str, &[&str])] = &[
        ("messages", "id", &["body"]),
        ("memories", "id", &["text", "summary"]),
        ("memory_revisions", "rowid", &["text", "summary"]),
        ("tasks", "id", &["text", "note", "patch"]),
        ("instructions_proposals", "request_id", &["content"]),
        ("agent_requests", "message_id", &["summary", "result"]),
    ];
    for (table, key, columns) in fields {
        for c in *columns {
            let mut changed = Vec::new();
            let sql = format!("SELECT {key}, {c} FROM {table} WHERE {c} LIKE '%m=%' OR {c} LIKE '%' || char(65532) || '%'");
            let mut rows = conn.query(&sql, ()).await?;
            while let Some(row) = rows.next().await? {
                let (k, text) = (row.get_value(0)?, row.get::<Option<String>>(1)?);
                let Some(text) = text else { continue };
                let after = renamed(&text);
                if after != text {
                    changed.push((k, after));
                }
            }
            drop(rows);
            for (k, after) in changed {
                conn.execute(&format!("UPDATE {table} SET {c} = ?2 WHERE {key} = ?1"), (k, after)).await?;
            }
        }
    }
    histories(conn).await?;
    let mut drafts = Vec::new();
    let mut rows = conn.query("SELECT rowid, attachments FROM drafts WHERE attachments <> ''", ()).await?;
    while let Some(row) = rows.next().await? {
        drafts.push((row.get::<i64>(0)?, row.get::<String>(1)?));
    }
    drop(rows);
    for (row, files) in drafts {
        let named: Vec<String> = files
            .split(',')
            .filter_map(|n| n.trim().parse::<i64>().ok())
            .map(|n| Id::of_number(F, n).to_string())
            .collect();
        conn.execute("UPDATE drafts SET attachments = ?2 WHERE rowid = ?1", (row, named.join(","))).await?;
    }
    Ok(())
}

/// Every message's history with each of its versions renamed (see `renamed`): its first version kept as its text, each
/// edit as the delta from the version before, both renamed. A history that cannot be read back (damaged) is left.
async fn histories(conn: &turso::Connection) -> turso::Result<()> {
    let mut kept: HashMap<i64, Vec<(i64, String)>> = HashMap::new();
    let mut rows = conn.query("SELECT message_id, n, change FROM message_edits ORDER BY message_id, n", ()).await?;
    while let Some(row) = rows.next().await? {
        kept.entry(row.get::<i64>(0)?).or_default().push((row.get::<i64>(1)?, row.get::<String>(2)?));
    }
    drop(rows);
    for (message, edits) in kept {
        let Some(versions) = read_back(&edits) else { continue };
        let renamed: Vec<String> = versions.iter().map(|v| renamed(v)).collect();
        if renamed == versions {
            continue;
        }
        for (i, (n, _)) in edits.iter().enumerate() {
            let change = match i {
                0 => renamed[0].clone(),
                _ => delta::to_json(&delta::between(&renamed[i - 1], &renamed[i])),
            };
            conn.execute("UPDATE message_edits SET change = ?3 WHERE message_id = ?1 AND n = ?2", (message, *n, change)).await?;
        }
    }
    Ok(())
}

/// The versions a history's rows make (its first text, then each edit's delta), or none if they do not read back.
fn read_back(edits: &[(i64, String)]) -> Option<Vec<String>> {
    let (first, rest) = edits.split_first()?;
    let mut versions = vec![first.1.clone()];
    for (_, change) in rest {
        let before = versions.last()?;
        versions.push(delta::apply(before, &delta::from_json(change).ok()?).ok()?);
    }
    Some(versions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{f, m};

    #[test]
    fn marks_and_links_name_identifiers() {
        let text = "See \u{FFFC}42\u{FFFC} and [that](/?m=4942), ?w=team&m=7 or /?w=x&amp;m=8.\n\
                    Not https://elsewhere.example/?m=9, nor km=5, nor \u{FFFC}0\u{FFFC}.";
        assert_eq!(
            renamed(text),
            format!(
                "See {} and [that](/?m={}), ?w=team&m={} or /?w=x&amp;m={}.\n\
                 Not https://elsewhere.example/?m=9, nor km=5, nor \u{FFFC}0\u{FFFC}.",
                polybius_protocol::marks::mark(f(42)),
                m(4942),
                m(7),
                m(8)
            )
        );
    }

    /// Each message keeps its moment, or a few milliseconds later where it shared it: no two share one, those of one
    /// moment in their numbers' order, and none at 0, before every message.
    #[tokio::test]
    async fn messages_get_moments_of_their_own_in_order() {
        let db = turso::Builder::new_local(":memory:").build().await.unwrap();
        let conn = db.connect().unwrap();
        conn.execute_batch(
            "CREATE TABLE messages (id INTEGER PRIMARY KEY, created_at INTEGER NOT NULL);
             INSERT INTO messages (id, created_at) VALUES (1, 0), (2, 0), (3, 100), (4, 2000), (5, 400), (6, 400),
                    (7, 401), (8, 2000);",
        )
        .await
        .unwrap();
        in_order(&conn).await.unwrap();
        let mut rows = conn.query("SELECT id, created_at FROM messages ORDER BY id", ()).await.unwrap();
        let mut placed = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            placed.push((row.get::<i64>(0).unwrap(), row.get::<i64>(1).unwrap()));
        }
        assert_eq!(placed, [(1, 1), (2, 2), (3, 100), (4, 2000), (5, 400), (6, 401), (7, 402), (8, 2001)]);
    }

    #[test]
    fn a_history_reads_back_or_is_left() {
        let edits = vec![(0, "Hello \u{FFFC}3\u{FFFC}".to_owned()), (1, r#"[6,-3,"world"]"#.to_owned())];
        assert_eq!(read_back(&edits), Some(vec!["Hello \u{FFFC}3\u{FFFC}".to_owned(), "Hello world".to_owned()]));
        assert_eq!(read_back(&[(0, "a".to_owned()), (1, "[5]".to_owned())]), None);
    }
}
