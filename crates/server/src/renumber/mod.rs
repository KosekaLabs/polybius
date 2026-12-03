//! What the migrations that give records identifiers in place of numbers share (an ID is never an index): each kind of
//! record (messages, channels, people…) goes in a step of its own, and each step, in its transaction, does the same
//! three things with the columns that name a record of that kind:
//!
//! 1. it keeps, in `legacy_ids`, the identifier each number found there names from then on (`Id::of_number`): the
//!    record's own, and those its references name, even a record gone since (`record`);
//! 2. its own Rust rewrites what names such a record inside a text (a link, a mark, a JSON record);
//! 3. each table holding such a column is made again with that column as text, every number replaced by its
//!    identifier (`rebuild`), its indexes made again, and the counter of a table keyed by a number gone.
//!
//! A column's `0` meant "none" where a key could not hold `NULL` (the conversation outside threads); it becomes `''`.
//! `legacy_ids` stays: the record of which numbers existed, for the old numbers that past logs and notes still cite.

use polybius_protocol::{Id, Kind};

use crate::message_edits::delta;

pub(crate) mod accounts;
pub(crate) mod channels;
pub(crate) mod messages;
pub(crate) mod people;

/// A column that names a record of `kind` by its number: in every row, or only in the rows `only` (a condition on
/// the row) takes, where a column names records of several kinds (one `Column` for each).
#[derive(Clone, Copy, Debug)]
pub struct Column {
    pub table: &'static str,
    pub column: &'static str,
    pub kind: Kind,
    pub only: Option<&'static str>,
}

/// A column naming a record of `kind`.
pub const fn column(table: &'static str, column: &'static str, kind: Kind) -> Column {
    Column { table, column, kind, only: None }
}

/// A column naming a record of `kind` in the rows `only` takes (see `Column`).
pub const fn column_where(table: &'static str, column: &'static str, kind: Kind, only: &'static str) -> Column {
    Column { table, column, kind, only: Some(only) }
}

/// Keeps in `legacy_ids` the identifier of every number found in `columns` (none: `NULL`, and `0` where it meant none).
pub async fn record(conn: &turso::Connection, columns: &[Column]) -> turso::Result<()> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS legacy_ids (kind TEXT NOT NULL, number INTEGER NOT NULL, id TEXT NOT NULL,
            PRIMARY KEY (kind, number))",
        (),
    )
    .await?;
    for at in columns {
        let mut numbers = Vec::new();
        let sql = format!(
            "SELECT DISTINCT {c} FROM {t} WHERE typeof({c}) = 'integer' AND {c} <> 0 AND ({only})",
            c = quoted(at.column),
            t = quoted(at.table),
            only = at.only.unwrap_or("1")
        );
        let mut rows = conn.query(sql, ()).await?;
        while let Some(row) = rows.next().await? {
            numbers.push(row.get::<i64>(0)?);
        }
        drop(rows);
        for n in numbers {
            let id = Id::of_number(at.kind, n);
            conn.execute(
                "INSERT OR IGNORE INTO legacy_ids (kind, number, id) VALUES (?1, ?2, ?3)",
                (at.kind.word(), n, id),
            )
            .await?;
        }
    }
    Ok(())
}

/// The number `id` (of `kind`) had before records of its kind had identifiers, if it had one (`legacy_ids`): for
/// what an earlier version named by that number and is still found by it (a folder, a log's line).
pub async fn number_of(db: &crate::db::Db, kind: Kind, id: Id) -> Option<i64> {
    let conn = db.conn().await;
    let mut rows =
        conn.query("SELECT number FROM legacy_ids WHERE kind = ?1 AND id = ?2", (kind.word(), id)).await.ok()?;
    rows.next().await.ok()??.get(0).ok()
}

/// The step's tables made again: the numbers each of `columns` holds kept first (`record`), then each table they are in
/// made again once (`rebuild`).
pub async fn rebuild_all(conn: &turso::Connection, columns: &[Column]) -> turso::Result<()> {
    record(conn, columns).await?;
    let mut tables: Vec<&str> = columns.iter().map(|c| c.table).collect();
    tables.sort_unstable();
    tables.dedup();
    for table in tables {
        rebuild(conn, table, columns).await?;
    }
    Ok(())
}

/// Each setting whose key names a record by its number (`key_renamed` gives its new key) or whose value holds one
/// (`value_renamed`, from its new key and its value, gives its new value), naming it by its identifier.
pub async fn rename_settings(
    conn: &turso::Connection,
    key_renamed: impl Fn(&str) -> Option<String>,
    value_renamed: impl Fn(&str, &str) -> Option<String>,
) -> turso::Result<()> {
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

/// Makes `table` again with each of `columns` (all of this table's) as text: its numbers replaced by their identifiers
/// (kept by `record` first), `0` by `''`, `NULL` left; its key, if one of them, a text one; its indexes made again; its
/// counter (a key the database numbered) gone with it, or, where its own key stays numbered (a memory's, holding a
/// message's number besides), kept as it was: the highest number it ever gave, so that none is given twice, even one
/// whose row was deleted since.
pub async fn rebuild(conn: &turso::Connection, table: &str, columns: &[Column]) -> turso::Result<()> {
    let mut names: Vec<&str> = columns.iter().filter(|c| c.table == table).map(|c| c.column).collect();
    names.dedup();
    let created = one_text(conn, "SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = ?1", table).await?;
    let next = format!("{table}_next");
    let made = schema_with_text(&created, &next, &names)
        .ok_or_else(|| turso::Error::Error(format!("The table {table}'s schema could not be read: {created}")))?;
    let mut indexes = Vec::new();
    let mut rows =
        conn.query("SELECT sql FROM sqlite_schema WHERE type = 'index' AND tbl_name = ?1 AND sql IS NOT NULL", [table]).await?;
    while let Some(row) = rows.next().await? {
        indexes.push(row.get::<String>(0)?);
    }
    drop(rows);
    let mut all = Vec::new();
    let mut rows = conn.query(format!("PRAGMA table_info({})", quoted(table)), ()).await?;
    while let Some(row) = rows.next().await? {
        all.push(row.get::<String>(1)?);
    }
    drop(rows);
    let values: Vec<String> = all
        .iter()
        .map(|name| {
            let named: Vec<&Column> = columns.iter().filter(|c| c.table == table && c.column == name).collect();
            if named.is_empty() {
                return quoted(name);
            }
            let kinds: String = named
                .iter()
                .map(|c| {
                    format!(
                        " WHEN {only} THEN (SELECT id FROM legacy_ids WHERE kind = '{kind}' AND number = {t}.{c})",
                        only = c.only.unwrap_or("1"),
                        c = quoted(name),
                        t = quoted(table),
                        kind = c.kind.word()
                    )
                })
                .collect();
            format!("CASE WHEN {c} IS NULL THEN NULL WHEN {c} = 0 THEN ''{kinds} ELSE '' END", c = quoted(name))
        })
        .collect();
    let list = all.iter().map(|n| quoted(n)).collect::<Vec<_>>().join(", ");
    conn.execute(&made, ()).await?;
    conn.execute(
        &format!("INSERT INTO {} ({list}) SELECT {} FROM {}", quoted(&next), values.join(", "), quoted(table)),
        (),
    )
    .await?;
    let sequence =
        one_text(conn, "SELECT name FROM sqlite_schema WHERE type = 'table' AND name = ?1", "sqlite_sequence").await.is_ok();
    let counter = match sequence {
        true => counter_of(conn, table).await?,
        false => None,
    };
    conn.execute(&format!("DROP TABLE {}", quoted(table)), ()).await?;
    if sequence {
        conn.execute("DELETE FROM sqlite_sequence WHERE name = ?1", [table]).await?;
    }
    conn.execute(&format!("ALTER TABLE {} RENAME TO {}", quoted(&next), quoted(table)), ()).await?;
    if let (Some(seq), true) = (counter, made.to_uppercase().contains("AUTOINCREMENT")) {
        conn.execute("DELETE FROM sqlite_sequence WHERE name = ?1", [table]).await?;
        conn.execute("INSERT INTO sqlite_sequence (name, seq) VALUES (?1, ?2)", (table, seq)).await?;
    }
    for index in indexes {
        conn.execute(&index, ()).await?;
    }
    Ok(())
}

/// Each row's moment (`created_at`) of `table` its place in the order its rows were written in: by their moments,
/// those of the same moment by their numbers, each moved forward a millisecond where it shared one with the one before
/// it, so that no two share one and each keeps the moment it shows, or one a few milliseconds later; never at 0 or
/// before, the place before every row (`chat::BEFORE_EVERY`), nor later than now (a clock set wrong once would
/// otherwise put every row written since after its moment, a new one being placed after the newest: see
/// `chat::insert_message`, `memory::remember`).
///
/// (By moments rather than numbers: each keeps the moment it shows. Where the two orders disagree, a clock stepped
/// back, a few rows show in another order, and what compared numbers takes the newest moment of those numbered up to
/// it: see `position_of`.)
pub async fn in_order(conn: &turso::Connection, table: &str) -> turso::Result<()> {
    let now = crate::db::now();
    let mut moved = Vec::new();
    let sql = format!("SELECT id, created_at FROM {} ORDER BY MIN(created_at, ?1), id", quoted(table));
    let mut rows = conn.query(&sql, [now]).await?;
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
        conn.execute(&format!("UPDATE {} SET created_at = ?2 WHERE id = ?1", quoted(table)), (id, at)).await?;
    }
    Ok(())
}

/// The position (see `in_order`) in `table` of the row numbered by `column` (in SQL): the newest moment of the rows
/// numbered up to it (0: none), so that every row a comparison of numbers counted as up to it still is (a read message
/// is never new again).
pub fn position_of(table: &str, column: &str) -> String {
    format!("COALESCE((SELECT MAX(created_at) FROM {} WHERE id <= {column}), 0)", quoted(table))
}

/// Text columns, each table's: its name, the column its rows are found by, and its columns of text.
pub type Texts = &'static [(&'static str, &'static str, &'static [&'static str])];

/// Each of the texts `fields` holding one of `holding` (SQL patterns for `LIKE`: only those are read) as `rename` makes
/// it.
pub async fn rewrite_texts(
    conn: &turso::Connection,
    fields: Texts,
    holding: &[&str],
    rename: fn(&str) -> String,
) -> turso::Result<()> {
    for (table, key, columns) in fields {
        for c in *columns {
            let mut changed = Vec::new();
            let held = holding.iter().map(|like| format!("{c} LIKE {like}")).collect::<Vec<_>>().join(" OR ");
            let mut rows = conn.query(&format!("SELECT {key}, {c} FROM {table} WHERE {held}"), ()).await?;
            while let Some(row) = rows.next().await? {
                let (k, text) = (row.get_value(0)?, row.get::<Option<String>>(1)?);
                let Some(text) = text else { continue };
                let after = rename(&text);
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
    Ok(())
}

/// Every message's history with each of its versions as `rename` makes it: its first version kept as its text, each
/// edit as the delta from the version before, both renamed. A history that cannot be read back (damaged) is left.
pub async fn rewrite_histories(conn: &turso::Connection, rename: fn(&str) -> String) -> turso::Result<()> {
    let mut kept: Vec<(turso::Value, Vec<(i64, String)>)> = Vec::new();
    let mut rows = conn.query("SELECT message_id, n, change FROM message_edits ORDER BY message_id, n", ()).await?;
    while let Some(row) = rows.next().await? {
        let (message, edit) = (row.get_value(0)?, (row.get::<i64>(1)?, row.get::<String>(2)?));
        match kept.last_mut() {
            Some((last, edits)) if *last == message => edits.push(edit),
            _ => kept.push((message, vec![edit])),
        }
    }
    drop(rows);
    for (message, edits) in kept {
        let Some(versions) = read_back(&edits) else { continue };
        let renamed: Vec<String> = versions.iter().map(|v| rename(v)).collect();
        if renamed == versions {
            continue;
        }
        for (i, (n, _)) in edits.iter().enumerate() {
            let change = match i {
                0 => renamed[0].clone(),
                _ => delta::to_json(&delta::between(&renamed[i - 1], &renamed[i])),
            };
            conn.execute("UPDATE message_edits SET change = ?3 WHERE message_id = ?1 AND n = ?2", (message.clone(), *n, change))
                .await?;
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

/// The highest number `table`'s counter gave, if it has one.
async fn counter_of(conn: &turso::Connection, table: &str) -> turso::Result<Option<i64>> {
    let mut rows = conn.query("SELECT seq FROM sqlite_sequence WHERE name = ?1", [table]).await?;
    Ok(match rows.next().await? {
        Some(row) => Some(row.get(0)?),
        None => None,
    })
}

/// The first column of the one row `sql` answers, as text.
async fn one_text(conn: &turso::Connection, sql: &str, arg: &str) -> turso::Result<String> {
    let mut rows = conn.query(sql, [arg]).await?;
    let row = rows.next().await?.ok_or(turso::Error::QueryReturnedNoRows)?;
    row.get::<String>(0)
}

/// A name, quoted for SQL.
fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The schema `created` (a `CREATE TABLE`), for the table `name`, each column of `text` a text column: `INTEGER` its
/// type no longer, no counter (`AUTOINCREMENT`), `''` its default where it was `0`, and never `NULL` if it is the key
/// (a text key, unlike a numbered one, could be). None if it is not a table's schema as SQLite keeps them.
fn schema_with_text(created: &str, name: &str, text: &[&str]) -> Option<String> {
    let open = created.find('(')?;
    let close = created.rfind(')')?;
    let parts = top_level_parts(&created[open + 1..close]);
    let columns: Vec<String> = parts
        .iter()
        .map(|part| {
            let trimmed = part.trim();
            let first = trimmed.split_whitespace().next().unwrap_or_default().trim_matches(|c| c == '"' || c == '`');
            if !text.contains(&first) {
                return trimmed.to_owned();
            }
            let mut words: Vec<String> = trimmed.split_whitespace().map(str::to_owned).collect();
            for word in words.iter_mut().skip(1) {
                if word.eq_ignore_ascii_case("INTEGER") {
                    *word = "TEXT".to_owned();
                }
            }
            words.retain(|w| !w.eq_ignore_ascii_case("AUTOINCREMENT"));
            for i in 1..words.len() {
                if words[i - 1].eq_ignore_ascii_case("DEFAULT") && words[i] == "0" {
                    words[i] = "''".to_owned();
                }
            }
            // (A text key may hold NULL where an integer one never could: said right after the key, before what may
            // follow it, as `REFERENCES …`, which nothing may follow.)
            let not_null = words.windows(2).any(|w| w[0].eq_ignore_ascii_case("NOT") && w[1].eq_ignore_ascii_case("NULL"));
            let key = words.windows(2).position(|w| w[0].eq_ignore_ascii_case("PRIMARY") && w[1].eq_ignore_ascii_case("KEY"));
            if let (Some(key), false) = (key, not_null) {
                words.splice(key + 2..key + 2, ["NOT".to_owned(), "NULL".to_owned()]);
            }
            words.join(" ")
        })
        .collect();
    Some(format!("CREATE TABLE {} ({})", quoted(name), columns.join(", ")))
}

/// The parts of a schema's body, split at its commas outside parentheses and quotes.
fn top_level_parts(body: &str) -> Vec<String> {
    let (mut parts, mut current, mut depth, mut quote) = (Vec::new(), String::new(), 0_i32, None::<char>);
    for c in body.chars() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '\'' | '"' | '`') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth -= 1,
            (None, ',') if depth == 0 => {
                parts.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    if !current.trim().is_empty() {
        parts.push(current);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_history_reads_back_or_is_left() {
        let edits = vec![(0, "Hello \u{FFFC}3\u{FFFC}".to_owned()), (1, r#"[6,-3,"world"]"#.to_owned())];
        assert_eq!(read_back(&edits), Some(vec!["Hello \u{FFFC}3\u{FFFC}".to_owned(), "Hello world".to_owned()]));
        assert_eq!(read_back(&[(0, "a".to_owned()), (1, "[5]".to_owned())]), None);
    }

    #[test]
    fn a_schema_gets_its_columns_as_text() {
        let made = schema_with_text(
            "CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, channel_id INTEGER NOT NULL, \
             thread_root INTEGER NOT NULL DEFAULT 0, body TEXT NOT NULL DEFAULT 'a, (b)', \
             FOREIGN KEY (thread_root) REFERENCES messages(id), PRIMARY KEY (id, channel_id))",
            "messages_next",
            &["id", "thread_root"],
        );
        assert_eq!(
            made.as_deref(),
            Some(
                "CREATE TABLE \"messages_next\" (id TEXT PRIMARY KEY NOT NULL, channel_id INTEGER NOT NULL, \
                 thread_root TEXT NOT NULL DEFAULT '', body TEXT NOT NULL DEFAULT 'a, (b)', \
                 FOREIGN KEY (thread_root) REFERENCES messages(id), PRIMARY KEY (id, channel_id))"
            )
        );
        assert_eq!(schema_with_text("nothing", "x", &[]), None);
        // (Nothing may follow a reference: the key's NOT NULL goes right after it.)
        let made = schema_with_text(
            "CREATE TABLE line_comments (message_id INTEGER PRIMARY KEY REFERENCES messages(id), path TEXT)",
            "line_comments_next",
            &["message_id"],
        );
        assert_eq!(
            made.as_deref(),
            Some("CREATE TABLE \"line_comments_next\" (message_id TEXT PRIMARY KEY NOT NULL REFERENCES messages(id), path TEXT)")
        );
    }

    /// A table keyed by its own numbers, made again for a column naming another kind's, keeps its counter: a number
    /// given once is never given again, even that of a row deleted since.
    #[tokio::test]
    async fn a_table_keyed_by_its_own_numbers_keeps_its_counter() {
        let db = turso::Builder::new_local(":memory:").build().await.unwrap();
        let conn = db.connect().unwrap();
        conn.execute_batch(
            "CREATE TABLE notes (id INTEGER PRIMARY KEY AUTOINCREMENT, message INTEGER, words TEXT NOT NULL);
             INSERT INTO notes (message, words) VALUES (4, 'first'), (5, 'second'), (6, 'third');
             DELETE FROM notes WHERE words = 'third';",
        )
        .await
        .unwrap();
        let columns = [column("notes", "message", Kind::Message)];
        record(&conn, &columns).await.unwrap();
        rebuild(&conn, "notes", &columns).await.unwrap();
        conn.execute("INSERT INTO notes (message, words) VALUES (NULL, 'fourth')", ()).await.unwrap();
        let mut rows = conn.query("SELECT id, message FROM notes ORDER BY id", ()).await.unwrap();
        let mut read = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            read.push((row.get::<i64>(0).unwrap(), row.get::<Option<String>>(1).unwrap()));
        }
        let of = |n| Some(Id::of_number(Kind::Message, n).to_string());
        assert_eq!(read, [(1, of(4)), (2, of(5)), (4, None)]);
    }

    #[tokio::test]
    async fn a_table_is_made_again_keyed_by_identifiers() {
        let db = turso::Builder::new_local(":memory:").build().await.unwrap();
        let conn = db.connect().unwrap();
        conn.execute_batch(
            "CREATE TABLE notes (id INTEGER PRIMARY KEY AUTOINCREMENT, root INTEGER NOT NULL DEFAULT 0, about INTEGER,
                 words TEXT NOT NULL);
             CREATE INDEX notes_by_root ON notes (root, id);
             INSERT INTO notes (root, about, words) VALUES (0, NULL, 'first'), (1, 7, 'second'), (1, 99, 'third');",
        )
        .await
        .unwrap();
        let note = Kind::Message;
        let columns = [column("notes", "id", note), column("notes", "root", note), column("notes", "about", Kind::User)];
        record(&conn, &columns).await.unwrap();
        rebuild(&conn, "notes", &columns).await.unwrap();
        let mut rows = conn.query("SELECT id, root, about, words FROM notes ORDER BY words", ()).await.unwrap();
        let mut read = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            read.push((row.get::<String>(0).unwrap(), row.get::<String>(1).unwrap(), row.get::<Option<String>>(2).unwrap()));
        }
        let of = |kind, n| Id::of_number(kind, n).to_string();
        assert_eq!(
            read,
            [
                (of(note, 1), String::new(), None),
                (of(note, 2), of(note, 1), Some(of(Kind::User, 7))),
                (of(note, 3), of(note, 1), Some(of(Kind::User, 99))),
            ]
        );
        // Its index is made again, and a new row needs its identifier.
        let mut rows = conn.query("SELECT count(*) FROM sqlite_schema WHERE name = 'notes_by_root'", ()).await.unwrap();
        assert_eq!(rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(), 1);
        drop(rows);
        assert!(conn.execute("INSERT INTO notes (words) VALUES ('no key')", ()).await.is_err());
        // Its counter is gone, wherever the database kept it.
        let mut rows = conn
            .query("SELECT name FROM sqlite_schema WHERE name LIKE '%autoincrement%' OR name = 'sqlite_sequence'", ())
            .await
            .unwrap();
        let mut left = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            left.push(row.get::<String>(0).unwrap());
        }
        drop(rows);
        if left.iter().any(|n| n == "sqlite_sequence") {
            let mut rows = conn.query("SELECT count(*) FROM sqlite_sequence WHERE name = 'notes'", ()).await.unwrap();
            assert_eq!(rows.next().await.unwrap().unwrap().get::<i64>(0).unwrap(), 0);
        }
        left.retain(|n| n != "sqlite_sequence");
        assert!(left.is_empty(), "{left:?}");
    }
}
