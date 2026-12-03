//! The step of `db::MIGRATIONS` that gives people and agents identifiers in place of numbers (see `renumber`), and with
//! them the records still numbered: memories, jobs and watches, notices, pull requests, and the journals of renamed
//! channels and workspaces (their batches, their moves, the workspace a batch comes from). A person's identifier is
//! made from their number (`Id::of_number`), as the accounts' step makes it (`renumber::accounts`): each database gives
//! a person the same one on its own. As it is frozen with its step, nothing outside it uses it.
//!
//! Before the tables are made again, each memory's moment is made its place in the order memories were written in, no
//! two the same (`renumber::in_order`), as messages' were, and how far a renamed channel's or workspace's step went
//! through the memories by their numbers becomes how far it goes by their moments. Besides the columns:
//!
//! - the settings named by an agent's or a person's number are named by their identifier, and those that hold one (the
//!   first agent, for whom an agent's copy works, who turned an agent's wake-ups on) hold the identifier;
//! - a mention of a party in a text (`<@N>`) names them by their identifier, in every version of a message's history
//!   too, and a push's record names its people and its pull request by theirs;
//! - the agents' sessions kept through a restart, which name people by number, are not taken back (their tools
//!   changed anyway: each one's work goes on in a new session).

use std::sync::LazyLock;

use polybius_protocol::{Id, Kind};
use regex::Regex;
use serde_json::Value;

use super::{Column, Texts, column, in_order, position_of, rebuild, record, rewrite_histories, rewrite_texts};

const U: Kind = Kind::User;

/// Every column that names a party, or a record numbered still, by its number.
const COLUMNS: &[Column] = &[
    column("users", "id", U),
    column("agent_answered", "agent_id", U),
    column("agent_answered", "asked_by", U),
    column("agent_grants", "agent_id", U),
    column("agent_jobs", "id", Kind::Job),
    column("agent_jobs", "agent_id", U),
    column("agent_jobs", "asker_id", U),
    column("agent_kept_session", "agent_id", U),
    column("agent_notices", "id", Kind::Notice),
    column("agent_notices", "agent_id", U),
    column("agent_notices", "asker_id", U),
    column("agent_pending", "agent_id", U),
    column("agent_pending", "asked_by", U),
    column("agent_posts", "asked_by", U),
    column("agent_requests", "decided_by", U),
    column("agent_requests", "agent_id", U),
    column("agent_requests", "asked_by", U),
    column("agent_session", "agent_id", U),
    column("agent_sessions", "agent_id", U),
    column("agent_under_way", "agent_id", U),
    column("agent_under_way", "asker_id", U),
    column("agent_usage", "agent_id", U),
    column("attachments", "uploader_id", U),
    column("channels", "created_by", U),
    column("connected_time", "user_id", U),
    column("drafts", "user_id", U),
    column("file_fetches", "user_id", U),
    column("former_members", "user_id", U),
    column("grants", "user_id", U),
    column("grants", "granted_by", U),
    column("line_comments", "pull_id", Kind::Pull),
    column("members", "user_id", U),
    column("memories", "id", Kind::Memory),
    column("memories", "agent_id", U),
    column("memories", "subject_id", U),
    column("memories", "asked_by", U),
    column("memories", "written_by", U),
    column("memory_revisions", "memory_id", Kind::Memory),
    column("memory_revisions", "written_by", U),
    column("memory_revisions", "replaced_by", U),
    column("messages", "author_id", U),
    column("messages", "via_agent", U),
    column("pull_requests", "id", Kind::Pull),
    column("pull_requests", "author_id", U),
    column("pull_requests", "merged_by", U),
    column("reads", "user_id", U),
    column("repositories", "created_by", U),
    column("reviews", "pull_id", Kind::Pull),
    column("reviews", "user_id", U),
    column("slug_links_done", "origin", Kind::Workspace),
    column("slug_links_done", "batch", Kind::SlugBatch),
    column("slug_marks", "batch", Kind::SlugBatch),
    column("slug_moves", "batch", Kind::SlugBatch),
    column("tasks", "asked_by", U),
    column("tasks", "added_by", U),
    column("tasks", "agent_id", U),
    column("tasks", "closed_by", U),
    column("tasks", "patched_by", U),
    column("voice_positions", "user_id", U),
    column("workspace_links_done", "move_id", Kind::WorkspaceMove),
];

/// The step's statements, once its Rust has made the tables again: memories kept in the order they were written by
/// their moments, no two the same.
pub(crate) const SQL: &str = "
    CREATE UNIQUE INDEX memories_by_moment ON memories(created_at);
";

/// What the step makes in Rust, in its transaction (see the module's words).
pub(crate) fn prepare(conn: &turso::Connection) -> std::pin::Pin<Box<dyn Future<Output = turso::Result<()>> + Send + '_>> {
    Box::pin(async move {
        in_order(conn, "memories").await?;
        positions(conn).await?;
        settings(conn).await?;
        texts(conn).await?;
        pushes(conn).await?;
        conn.execute("DELETE FROM agent_kept_session", ()).await?;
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

/// How far a renamed channel's step (`slug_marks`, its unit `memories`) or a renamed workspace's
/// (`workspace_links_done`) went through the memories, by their numbers, as how far it goes by their moments: what it
/// stops at, every memory it would have gone through (and maybe a few more); how far it went, back to the start, as a
/// memory followed already is left as it is.
async fn positions(conn: &turso::Connection) -> turso::Result<()> {
    let to = position_of("memories", "slug_marks.upto");
    conn.execute(&format!("UPDATE slug_marks SET upto = {to}, cursor = 0 WHERE unit = 'memories' AND upto <> 0"), ()).await?;
    let to = position_of("memories", "workspace_links_done.memories_upto");
    let sql = format!("UPDATE workspace_links_done SET memories_upto = {to}, memories_cursor = 0 WHERE memories_upto <> 0");
    conn.execute(&sql, ()).await?;
    Ok(())
}

/// The prefixes of the settings named by an agent's number after them (`agent_harness_4`, `broker_4`).
const AGENT_KEYED: &str = r"^((?:agent_[a-z_]+|broker)_)([0-9]{1,18})$";

/// The prefixes of the settings named by a person's number after them (`language:4`), in both databases.
pub(crate) const PERSON_KEYED: &[&str] = &[
    "language:",
    "clock:",
    "commit_name:",
    "commit_email:",
    "sign_commits:",
    "agents_commit:",
    "agents_write:",
    "suggestions_off:",
    "joined_untold:",
    "whereabouts:",
];

/// `key`, a setting's, naming its agent or person by their identifier where it named them by their number (see
/// `AGENT_KEYED`, `PERSON_KEYED`).
pub(crate) fn key_renamed(key: &str) -> Option<String> {
    static AGENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(AGENT_KEYED).expect("a valid pattern"));
    if let Some(found) = AGENT.captures(key) {
        let number = found[2].parse::<i64>().ok()?;
        return Some(format!("{}{}", &found[1], Id::of_number(U, number)));
    }
    let prefix = PERSON_KEYED.iter().find(|p| key.starts_with(**p))?;
    let rest = &key[prefix.len()..];
    let number = rest.parse::<i64>().ok().filter(|_| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))?;
    Some(format!("{prefix}{}", Id::of_number(U, number)))
}

/// A setting's value holding a party's number (the first agent's, for whom an agent's copy works), as their
/// identifier; or, for an agent's wake-ups (`agent_wake_<agent>`), the head who turned them on (`by`). None: left.
fn value_renamed(key: &str, value: &str) -> Option<String> {
    let number = |text: &str| text.trim().parse::<i64>().ok().filter(|_| text.trim().bytes().all(|b| b.is_ascii_digit()));
    if key == "first_agent" || key.starts_with("agent_copy_for:") {
        return number(value).map(|n| Id::of_number(U, n).to_string());
    }
    let agent_wake = key.strip_prefix("agent_wake_").is_some_and(|rest| !rest.contains('_'));
    if agent_wake {
        let mut plan: Value = serde_json::from_str(value).ok()?;
        let by = plan.get("by")?.as_i64()?;
        plan["by"] = Value::String(Id::of_number(U, by).to_string());
        return Some(plan.to_string());
    }
    None
}

/// Each setting named by a party's number named by their identifier, and each holding one holding it (see
/// `key_renamed`, `value_renamed`).
async fn settings(conn: &turso::Connection) -> turso::Result<()> {
    let mut kept = Vec::new();
    let mut rows = conn.query("SELECT key, value FROM settings", ()).await?;
    while let Some(row) = rows.next().await? {
        kept.push((row.get::<String>(0)?, row.get::<Option<String>>(1)?));
    }
    drop(rows);
    for (key, value) in kept {
        let new_key = key_renamed(&key).unwrap_or_else(|| key.clone());
        let new_value = value.as_deref().and_then(|v| value_renamed(&new_key, v)).or(value.clone());
        if new_key != key || new_value != value {
            conn.execute("DELETE FROM settings WHERE key = ?1", [key.as_str()]).await?;
            conn.execute("INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)", (new_key, new_value)).await?;
        }
    }
    Ok(())
}

/// Each mention of a party in the texts that may hold one, and in every version of a message's history, naming them by
/// their identifier (`handles::referring_by_identifier`).
async fn texts(conn: &turso::Connection) -> turso::Result<()> {
    let fields: Texts = &[
        ("messages", "id", &["body"]),
        ("drafts", "rowid", &["body"]),
        ("pull_requests", "id", &["body"]),
        ("memories", "id", &["text", "summary"]),
        ("memory_revisions", "rowid", &["text", "summary"]),
        ("tasks", "id", &["text", "note", "patch"]),
        ("instructions_proposals", "request_id", &["content"]),
        ("agent_requests", "message_id", &["summary", "result"]),
    ];
    rewrite_texts(conn, fields, &["'%<@%'"], polybius_protocol::handles::referring_by_identifier).await?;
    rewrite_histories(conn, polybius_protocol::handles::referring_by_identifier).await
}

/// A number in `value`, if it holds one, as the identifier of a record of `kind`.
fn named(value: &mut Value, kind: Kind) -> bool {
    match value.as_i64() {
        Some(n) => {
            *value = Value::String(Id::of_number(kind, n).to_string());
            true
        }
        None => false,
    }
}

/// A push's record (`messages.push`, see `Push`) naming its people and the pull request it merged by their
/// identifiers: who made it, each commit's author and committer, the pull request. None if it is no push's, or names
/// none by number.
pub(crate) fn push_renamed(json: &str) -> Option<String> {
    let mut push: Value = serde_json::from_str(json).ok()?;
    push.get("repository")?;
    let mut changed = false;
    if let Some(by) = push.get_mut("made_by") {
        changed |= named(by, U);
    }
    if let Some(pull) = push.get_mut("merged").and_then(|m| m.get_mut("id")) {
        changed |= named(pull, Kind::Pull);
    }
    for update in push.get_mut("refs").and_then(Value::as_array_mut).into_iter().flatten() {
        for commit in update.get_mut("commits").and_then(Value::as_array_mut).into_iter().flatten() {
            for field in ["author_id", "committer_id"] {
                if let Some(party) = commit.get_mut(field) {
                    changed |= named(party, U);
                }
            }
        }
    }
    changed.then(|| push.to_string())
}

/// Each push's record naming its people and its pull request by their identifiers (see `push_renamed`).
async fn pushes(conn: &turso::Connection) -> turso::Result<()> {
    let mut changed = Vec::new();
    let mut rows = conn.query("SELECT id, push FROM messages WHERE push LIKE '%\"repository\"%'", ()).await?;
    while let Some(row) = rows.next().await? {
        let (id, push) = (row.get_value(0)?, row.get::<String>(1)?);
        if let Some(after) = push_renamed(&push) {
            changed.push((id, after));
        }
    }
    drop(rows);
    for (id, after) in changed {
        conn.execute("UPDATE messages SET push = ?2 WHERE id = ?1", (id, after)).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a mention of a party by number looks like (see `texts`).
    static OLD_MENTION: LazyLock<Regex> = LazyLock::new(|| Regex::new("<@([0-9]{1,18})>").expect("a valid pattern"));

    fn u(n: i64) -> Id {
        Id::of_number(U, n)
    }

    #[test]
    fn settings_named_by_a_party_s_number_are_named_by_their_identifier() {
        assert_eq!(key_renamed("agent_harness_4"), Some(format!("agent_harness_{}", u(4))));
        assert_eq!(key_renamed("agent_wake_place_12"), Some(format!("agent_wake_place_{}", u(12))));
        assert_eq!(key_renamed("broker_4"), Some(format!("broker_{}", u(4))));
        assert_eq!(key_renamed("language:3"), Some(format!("language:{}", u(3))));
        let named = format!("agent_harness_{}", u(4));
        let kept = [named, "mirror:4".into(), "first_agent".into(), "language:".into(), "agent_4".into()];
        for kept in kept {
            assert_eq!(key_renamed(&kept), None, "{kept}");
        }
        assert_eq!(value_renamed("first_agent", "4"), Some(u(4).to_string()));
        assert_eq!(value_renamed("agent_copy_for:x", "2"), Some(u(2).to_string()));
        let plan = value_renamed(&format!("agent_wake_{}", u(4)), r#"{"on":true,"minutes":60,"by":1}"#).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&plan).unwrap()["by"], u(1).to_string());
        assert_eq!(value_renamed(&format!("agent_wake_{}", u(4)), r#"{"on":false,"minutes":60}"#), None);
        assert_eq!(value_renamed(&format!("agent_wake_last_{}", u(4)), "1700"), None);
        assert_eq!(value_renamed("first_agent", &u(4).to_string()), None);
    }

    #[test]
    fn a_push_names_its_people_and_its_pull_request_by_their_identifiers() {
        let before = concat!(
            r#"{"repository":"r","refs":[{"commits":[{"author_id":3,"committer_id":null}]}],"#,
            r#""merged":{"id":7,"number":2,"title":"t"},"made_by":1}"#
        );
        let after: Value = serde_json::from_str(&push_renamed(before).unwrap()).unwrap();
        assert_eq!(after["made_by"], u(1).to_string());
        assert_eq!(after["merged"]["id"], Id::of_number(Kind::Pull, 7).to_string());
        assert_eq!(after["refs"][0]["commits"][0]["author_id"], u(3).to_string());
        assert_eq!(after["refs"][0]["commits"][0]["committer_id"], Value::Null);
        assert_eq!(push_renamed(&after.to_string()), None, "named already");
        assert_eq!(push_renamed(r#"{"by":"polybius"}"#), None, "no push's");
    }

    /// The step on a database as the step before left it: people, their mentions, memories and their moments, the
    /// settings and the journals, each named by identifiers.
    #[tokio::test]
    async fn people_and_what_names_them_are_named_by_identifiers() {
        let db = turso::Builder::new_local(":memory:").build().await.unwrap();
        let conn = db.connect().unwrap();
        conn.execute_batch(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, username TEXT NOT NULL);
             CREATE TABLE messages (id TEXT PRIMARY KEY, author_id INTEGER NOT NULL, via_agent INTEGER, body TEXT NOT NULL,
                 push TEXT, created_at INTEGER NOT NULL);
             CREATE TABLE message_edits (message_id TEXT NOT NULL, n INTEGER NOT NULL, at INTEGER NOT NULL,
                 change TEXT NOT NULL, PRIMARY KEY (message_id, n));
             CREATE TABLE memories (id INTEGER PRIMARY KEY AUTOINCREMENT, agent_id INTEGER NOT NULL, text TEXT NOT NULL,
                 summary TEXT, created_at INTEGER NOT NULL);
             CREATE TABLE memory_revisions (memory_id INTEGER NOT NULL, revision INTEGER NOT NULL, text TEXT NOT NULL,
                 summary TEXT, written_by INTEGER);
             CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
             CREATE TABLE slug_marks (batch INTEGER NOT NULL, unit TEXT NOT NULL, mark TEXT, upto INTEGER NOT NULL DEFAULT 0,
                 cursor INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (batch, unit));
             CREATE TABLE workspace_links_done (move_id INTEGER PRIMARY KEY, memories_upto INTEGER NOT NULL DEFAULT 0,
                 memories_cursor INTEGER NOT NULL DEFAULT 0);
             INSERT INTO users (id, username) VALUES (1, 'ada'), (4, 'claude');
             INSERT INTO messages (id, author_id, via_agent, body, push, created_at) VALUES
                 ('m1', 1, NULL, 'Hi <@4>, and <@99> and <@x>', NULL, 10),
                 ('m2', 4, 4, 'Done.', '{\"repository\":\"r\",\"refs\":[],\"made_by\":1}', 20);
             INSERT INTO message_edits (message_id, n, at, change) VALUES ('m1', 0, 10, 'Hi <@4>');
             INSERT INTO memories (agent_id, text, summary, created_at)
             VALUES (4, 'Ada is <@1>', NULL, 500), (4, 'b', NULL, 500), (4, 'c', NULL, 400);
             INSERT INTO memory_revisions (memory_id, revision, text, summary, written_by) VALUES (1, 1, 'a', NULL, 1);
             INSERT INTO settings (key, value) VALUES ('agent_harness_4', '{}'), ('first_agent', '4'), ('language:1', 'fr');
             INSERT INTO slug_marks (batch, unit, upto, cursor) VALUES (1700, 'memories', 2, 1);
             INSERT INTO workspace_links_done (move_id, memories_upto, memories_cursor) VALUES (3, 3, 2);",
        )
        .await
        .unwrap();
        in_order(&conn, "memories").await.unwrap();
        positions(&conn).await.unwrap();
        settings(&conn).await.unwrap();
        let fields: Texts = &[("messages", "id", &["body"]), ("memories", "id", &["text", "summary"])];
        rewrite_texts(&conn, fields, &["'%<@%'"], polybius_protocol::handles::referring_by_identifier).await.unwrap();
        rewrite_histories(&conn, polybius_protocol::handles::referring_by_identifier).await.unwrap();
        pushes(&conn).await.unwrap();
        let tables = ["users", "messages", "memories", "memory_revisions", "slug_marks", "workspace_links_done"];
        let columns: Vec<Column> = COLUMNS.iter().copied().filter(|c| tables.contains(&c.table)).collect();
        record(&conn, &columns).await.unwrap();
        for table in tables {
            rebuild(&conn, table, &columns).await.unwrap();
        }
        let one = async |sql: &str| -> String {
            let mut rows = conn.query(sql, ()).await.unwrap();
            rows.next().await.unwrap().unwrap().get::<String>(0).unwrap()
        };
        let people = "SELECT group_concat(id, ' ') FROM (SELECT id FROM users ORDER BY username)";
        assert_eq!(one(people).await, format!("{} {}", u(1), u(4)));
        let body = one("SELECT body FROM messages WHERE id = 'm1'").await;
        assert_eq!(body, format!("Hi <@{}>, and <@{}> and <@x>", u(4), u(99)));
        assert!(!OLD_MENTION.is_match(&body));
        assert_eq!(one("SELECT change FROM message_edits WHERE message_id = 'm1'").await, format!("Hi <@{}>", u(4)));
        assert_eq!(one("SELECT author_id || ' ' || via_agent FROM messages WHERE id = 'm2'").await, format!("{0} {0}", u(4)));
        assert!(one("SELECT push FROM messages WHERE id = 'm2'").await.contains(&u(1).to_string()));
        // (Memories in the order they were written, each a moment of its own; named by the identifiers of their numbers.)
        let memory = |n: i64| Id::of_number(Kind::Memory, n);
        let order = one("SELECT group_concat(id, ' ') FROM (SELECT id FROM memories ORDER BY created_at)").await;
        assert_eq!(order, format!("{} {} {}", memory(3), memory(1), memory(2)));
        let moments = "SELECT group_concat(created_at, ' ') FROM (SELECT created_at FROM memories ORDER BY created_at)";
        assert_eq!(one(moments).await, "400 500 501");
        assert_eq!(one(&format!("SELECT text FROM memories WHERE id = '{}'", memory(1))).await, format!("Ada is <@{}>", u(1)));
        assert_eq!(one("SELECT memory_id || ' ' || written_by FROM memory_revisions").await, format!("{} {}", memory(1), u(1)));
        // (How far the journals went through the memories, by their moments: up to memory 2's, from the start again.)
        let marked = one("SELECT batch || ' ' || upto || ' ' || cursor FROM slug_marks").await;
        assert_eq!(marked, format!("{} 501 0", Id::of_number(Kind::SlugBatch, 1700)));
        let moved = one("SELECT move_id || ' ' || memories_upto || ' ' || memories_cursor FROM workspace_links_done").await;
        assert_eq!(moved, format!("{} 501 0", Id::of_number(Kind::WorkspaceMove, 3)));
        // (The settings.)
        let keys = "SELECT group_concat(key || '=' || value, ' ') FROM (SELECT key, value FROM settings ORDER BY key)";
        let keys = one(keys).await;
        assert_eq!(keys, format!("agent_harness_{0}={{}} first_agent={0} language:{1}=fr", u(4), u(1)));
    }
}
