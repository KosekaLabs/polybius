//! The upgrade test: data made by the oldest schema an installation may still have migrates to the current one, its
//! rows kept. An update from any release since then migrates the same way (each release's schema is a step on this
//! path), and an update rehearses it on a copy of the real data before it installs (see `migration_rehearsal`); this
//! test is the guarantee that the path holds for data of every age, before any release is cut.
//!
//! For each database (a workspace's, the installation's accounts), it makes the schema as of `OLDEST`, writes the rows
//! of that time (Ada, Bo, a channel, its messages; the workspace and its people for the accounts), then runs the
//! migrations one at a time, giving every table still empty a row of its own before each, so that every migration
//! meets tables with rows in them, as on a server that has been used. Then the first rows must still be there as they
//! were written, and every row of every table must read.

use crate::{accounts::ACCOUNT_MIGRATIONS, db::Db};

/// The oldest schema data may have when it is migrated: the first, for both databases. Every installation since the
/// first is supported; should this ever change (a release that no longer migrates data from before a version), its
/// release notes say so, and this says from which version.
const OLDEST: usize = 1;

/// A test's folder.
fn folder(name: &str) -> std::path::PathBuf {
    let at = std::env::temp_dir().join(format!("polybius-upgrade-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&at);
    std::fs::create_dir_all(&at).unwrap();
    at
}

/// The rows of `sql`'s first column, as text.
async fn texts(db: &Db, sql: &str) -> Vec<String> {
    let conn = db.conn().await;
    let mut rows = conn.query(sql, ()).await.unwrap_or_else(|e| panic!("{sql}: {e}"));
    let mut found = Vec::new();
    while let Some(row) = rows.next().await.unwrap() {
        found.push(match row.get_value(0).unwrap() {
            turso::Value::Integer(n) => n.to_string(),
            turso::Value::Text(t) => t,
            other => format!("{other:?}"),
        });
    }
    found
}

/// Gives each table that has no row a row of its own: each key, and each column without a default and not null, gets a
/// value of its type (numbers and texts counted from `seed`, so a unique column is never repeated; a person's or a channel's
/// id is 1, Ada's or the first channel's). A row its table refuses (a check of its own) is left out: the table stays
/// empty. Answers how many rows went in.
async fn fill_empty_tables(db: &Db, seed: i64) -> usize {
    let tables = texts(db, "SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%'").await;
    let mut added = 0;
    for (n, table) in tables.iter().enumerate() {
        let quoted = table.replace('"', "\"\"");
        if texts(db, &format!("SELECT count(*) FROM \"{quoted}\"")).await != ["0"] {
            continue;
        }
        let conn = db.conn().await;
        let mut rows = conn.query(format!("PRAGMA table_info(\"{quoted}\")"), ()).await.unwrap();
        let (mut names, mut values) = (Vec::new(), Vec::new());
        while let Some(row) = rows.next().await.unwrap() {
            let name: String = row.get(1).unwrap();
            let kind: String = row.get::<String>(2).unwrap_or_default().to_uppercase();
            let not_null = row.get::<i64>(3).unwrap_or(0) != 0;
            let has_default = !matches!(row.get_value(4).unwrap(), turso::Value::Null);
            let key = row.get::<i64>(5).unwrap_or(0) != 0;
            // (A key is given too, counted: a key the database would give itself could be another table's first id,
            // a message's say, and reach into the first rows.)
            if !key && (has_default || !not_null) {
                continue;
            }
            let value = seed * 1000 + i64::try_from(n).unwrap_or(0);
            // (A person's or a channel's id refers to Ada or the first channel; another id, a message's say, to none:
            // a row of a table's own never reaches into the first rows, which must stay as written.)
            let refers = ["user_id", "author_id", "channel_id", "workspace_id"].contains(&name.as_str())
                || name.ends_with("_by")
                || name == "author";
            names.push(format!("\"{}\"", name.replace('"', "\"\"")));
            values.push(if kind.contains("INT") {
                if refers { "1".to_owned() } else { value.to_string() }
            } else if kind.contains("REAL") || kind.contains("FLOA") || kind.contains("DOUB") {
                format!("{value}.5")
            } else if kind.contains("BLOB") {
                "x'00'".to_owned()
            } else {
                format!("'{table}-{value}'")
            });
        }
        drop(rows);
        let sql = if names.is_empty() {
            format!("INSERT INTO \"{quoted}\" DEFAULT VALUES")
        } else {
            format!("INSERT INTO \"{quoted}\" ({}) VALUES ({})", names.join(", "), values.join(", "))
        };
        if conn.execute(&sql, ()).await.is_ok() {
            added += 1;
        }
    }
    added
}

/// Migrates the database at `path` from its version `from` to the last of `migrations`, one step at a time, filling
/// its empty tables before each step (see `fill_empty_tables`). Answers it, migrated.
async fn migrate_used(path: &str, migrations: &'static [crate::db::Step], from: usize) -> Db {
    let mut filled = 0;
    for version in from..migrations.len() {
        let db = Db::open_with_before(path, migrations, version + 1).await.unwrap();
        filled += fill_empty_tables(&db, i64::try_from(version).unwrap()).await;
        drop(db);
        // (The next step, on data as it is now.)
        Db::open_with_before(path, migrations, version + 2)
            .await
            .unwrap_or_else(|e| panic!("migration {} failed on data of every age: {e}", version + 1));
    }
    assert!(filled > 0, "no table was given a row");
    Db::open_with(path, migrations).await.unwrap()
}

#[tokio::test]
async fn a_workspace_from_the_first_schema_migrates_to_the_current_one_with_its_rows() {
    let at = folder("workspace");
    let path = at.join("workspace.db").to_string_lossy().into_owned();
    {
        let first = Db::open_with_before(&path, crate::db::MIGRATIONS, OLDEST + 1).await.unwrap();
        let conn = first.conn().await;
        conn.execute_batch(
            "INSERT INTO users (id, username, display_name, password_hash, is_admin, created_at) VALUES
                (1, 'ada', 'Ada', 'x', 1, 1700000000000), (2, 'bo', 'Bo', 'x', 0, 1700000000001);
             INSERT INTO channels (id, kind, name, topic, created_by, created_at) VALUES
                (1, 'channel', 'design', 'Shapes and colours', 1, 1700000000002);
             INSERT INTO members (channel_id, user_id, joined_at) VALUES (1, 1, 1700000000003), (1, 2, 1700000000004);
             INSERT INTO messages (id, channel_id, author_id, thread_root, body, created_at) VALUES
                (1, 1, 1, NULL, 'Hello, Bo.', 1700000000005), (2, 1, 2, 1, 'Hello, Ada!', 1700000000006);",
        )
        .await
        .unwrap();
    }
    let db = migrate_used(&path, crate::db::MIGRATIONS, OLDEST).await;
    // (People named by identifiers since, the ones made from their numbers, as the accounts name them.)
    let (ada, bo) = (crate::ids::u(1), crate::ids::u(2));
    let sql = format!("SELECT username || ' ' || display_name FROM users WHERE id IN ('{ada}', '{bo}') ORDER BY created_at");
    assert_eq!(texts(&db, &sql).await, ["ada Ada", "bo Bo"]);
    // (Channels named by identifiers since, the ones made from their numbers.)
    let design = crate::ids::c(1);
    let sql = format!("SELECT name || ' · ' || topic FROM channels WHERE id = '{design}'");
    assert_eq!(texts(&db, &sql).await, ["design · Shapes and colours"]);
    let sql = format!("SELECT user_id FROM members WHERE channel_id = '{design}' ORDER BY joined_at");
    assert_eq!(texts(&db, &sql).await, [ada.to_string(), bo.to_string()]);
    // (Messages named by identifiers since, the ones made from their numbers.)
    let (one, two) = (crate::ids::m(1), crate::ids::m(2));
    let sql = format!(
        "SELECT author_id || ': ' || body || ' (' || coalesce(thread_root, '-') || ')' FROM messages
         WHERE id IN ('{one}', '{two}') ORDER BY created_at"
    );
    assert_eq!(texts(&db, &sql).await, [format!("{ada}: Hello, Bo. (-)"), format!("{bo}: Hello, Ada! ({one})")]);
    drop(db);
    // And every row of every table reads, as an update's rehearsal reads them.
    let read = Db::rehearse(&path, crate::db::MIGRATIONS).await.unwrap();
    assert_eq!((read.before, read.after), (crate::db::MIGRATIONS.len(), crate::db::MIGRATIONS.len()));
    assert!(read.rows > 0);
    let _ = std::fs::remove_dir_all(&at);
}

#[tokio::test]
async fn the_accounts_from_the_first_schema_migrate_to_the_current_one_with_their_rows() {
    let at = folder("accounts");
    let path = at.join("accounts.db").to_string_lossy().into_owned();
    {
        let first = Db::open_with_before(&path, ACCOUNT_MIGRATIONS, OLDEST + 1).await.unwrap();
        let conn = first.conn().await;
        conn.execute_batch(
            "INSERT INTO workspaces (id, slug, name, folder, id_base, created_by, created_at) VALUES
                (1, 'main', 'Main', 'abcdefghijkl', 0, 1, 1700000000000);
             INSERT INTO users (id, username, display_name, password_hash, is_agent, workspace_id, created_at) VALUES
                (1, 'ada', 'Ada', 'x', 0, NULL, 1700000000001), (2, 'claude', 'Claude', '', 1, 1, 1700000000002);
             INSERT INTO workspace_members (workspace_id, user_id, role, joined_at) VALUES
                (1, 1, 'head', 1700000000003), (1, 2, 'agent', 1700000000004);",
        )
        .await
        .unwrap();
    }
    let db = migrate_used(&path, ACCOUNT_MIGRATIONS, OLDEST).await;
    // (Named by identifiers since, the ones made from their numbers, as each workspace names its people.)
    let (main, ada, claude) = (crate::ids::w(1), crate::ids::u(1), crate::ids::u(2));
    let sql = format!("SELECT slug || ' ' || name || ' ' || folder FROM workspaces WHERE id = '{main}'");
    assert_eq!(texts(&db, &sql).await, ["main Main abcdefghijkl"]);
    let sql = format!("SELECT username || ' ' || is_agent FROM users WHERE id IN ('{ada}', '{claude}') ORDER BY created_at");
    assert_eq!(texts(&db, &sql).await, ["ada 0", "claude 1"]);
    let sql = format!("SELECT user_id || ' ' || role FROM workspace_members WHERE workspace_id = '{main}' ORDER BY joined_at");
    assert_eq!(texts(&db, &sql).await, [format!("{ada} head"), format!("{claude} agent")]);
    drop(db);
    let read = Db::rehearse(&path, ACCOUNT_MIGRATIONS).await.unwrap();
    assert_eq!(read.after, ACCOUNT_MIGRATIONS.len());
    let _ = std::fs::remove_dir_all(&at);
}
