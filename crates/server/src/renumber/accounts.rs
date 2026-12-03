//! The step of `accounts::ACCOUNT_MIGRATIONS` that gives the installation's people and agents, its workspaces, devices,
//! model providers and workspaces' moves identifiers in place of numbers (see `renumber`). A person's identifier is
//! made from their number (`Id::of_number`), as each workspace's step makes it (`renumber::people`): each database
//! gives a person the same one on its own, and a workspace the one its workspace's journals name it by. As it is
//! frozen with its step, nothing outside it uses it.
//!
//! Besides the columns, the settings named by a person's number are named by their identifier, and the first of each
//! workspace's ids (`id_base`, from when each workspace numbered its records from a range of its own) goes. A
//! provider's key, sealed for its number, is sealed anew for its identifier as the server starts
//! (`providers::reseal`): sealing needs the installation's key, which no step reads.

use polybius_protocol::Kind;

use super::{Column, column, rebuild, record};

const U: Kind = Kind::User;
const W: Kind = Kind::Workspace;

/// Every column that names a party, a workspace, a device, a provider or a workspace's move by its number.
const COLUMNS: &[Column] = &[
    column("users", "id", U),
    column("users", "workspace_id", W),
    column("workspaces", "id", W),
    column("workspaces", "created_by", U),
    column("workspace_members", "workspace_id", W),
    column("workspace_members", "user_id", U),
    column("grants", "user_id", U),
    column("grants", "granted_by", U),
    column("invites", "workspace_id", W),
    column("invites", "created_by", U),
    column("invites", "used_by", U),
    column("sessions", "user_id", U),
    column("push_subscriptions", "user_id", U),
    column("devices", "id", Kind::Device),
    column("devices", "user_id", U),
    column("device_keys", "user_id", U),
    column("device_keys", "device_id", Kind::Device),
    column("providers", "id", Kind::Provider),
    column("providers", "workspace_id", W),
    column("providers", "created_by", U),
    column("providers", "agent_id", U),
    column("provider_usage", "agent_id", U),
    column("provider_usage", "provider_id", Kind::Provider),
    column("passkeys", "user_id", U),
    column("recoveries", "user_id", U),
    column("recoveries", "created_by", U),
    column("retired_handles", "user_id", U),
    column("retired_handles", "workspace_id", W),
    column("handle_history", "user_id", U),
    column("handle_history", "workspace_id", W),
    column("workspace_moves", "id", Kind::WorkspaceMove),
    column("workspace_moves", "workspace_id", W),
];

/// The step's statements, once its Rust has made the tables again: a handle held by no one known (kept as `0`) is held
/// by `handle_history::UNKNOWN`; each workspace's range of ids goes.
pub(crate) const SQL: &str = "
    UPDATE handle_history SET user_id = 'nobody000000' WHERE user_id = '';
    ALTER TABLE workspaces DROP COLUMN id_base;
";

/// What the step makes in Rust, in its transaction (see the module's words).
pub(crate) fn prepare(conn: &turso::Connection) -> std::pin::Pin<Box<dyn Future<Output = turso::Result<()>> + Send + '_>> {
    Box::pin(async move {
        settings(conn).await?;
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

/// Each setting named by a person's number named by their identifier (see `people::PERSON_KEYED`).
async fn settings(conn: &turso::Connection) -> turso::Result<()> {
    let mut renamed = Vec::new();
    let mut rows = conn.query("SELECT key FROM settings", ()).await?;
    while let Some(row) = rows.next().await? {
        let key = row.get::<String>(0)?;
        if let Some(new) = super::people::key_renamed(&key) {
            renamed.push((key, new));
        }
    }
    drop(rows);
    for (key, new) in renamed {
        conn.execute("UPDATE OR REPLACE settings SET key = ?2 WHERE key = ?1", (key, new)).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use polybius_protocol::Id;

    use super::*;

    /// The step on accounts as the step before left them: people, workspaces, providers and what names them, each
    /// named by an identifier; a handle held by no one known, by `UNKNOWN`; the workspaces' ranges gone.
    #[tokio::test]
    async fn the_accounts_are_named_by_identifiers() {
        let db = turso::Builder::new_local(":memory:").build().await.unwrap();
        let conn = db.connect().unwrap();
        conn.execute_batch(
            "CREATE TABLE workspaces (id INTEGER PRIMARY KEY AUTOINCREMENT, slug TEXT NOT NULL UNIQUE, id_base INTEGER NOT NULL,
                 created_by INTEGER, created_at INTEGER NOT NULL);
             CREATE TABLE users (id INTEGER PRIMARY KEY, username TEXT NOT NULL, workspace_id INTEGER);
             CREATE TABLE handle_history (user_id INTEGER NOT NULL, handle TEXT NOT NULL, workspace_id INTEGER);
             CREATE TABLE providers (id INTEGER PRIMARY KEY AUTOINCREMENT, workspace_id INTEGER, agent_id INTEGER,
                 created_by INTEGER);
             CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT);
             INSERT INTO workspaces (slug, id_base, created_by, created_at)
             VALUES ('first', 0, 1, 0), ('second', 1099511627776, 1, 5);
             INSERT INTO users (id, username, workspace_id) VALUES (1, 'ada', NULL), (1099511627777, 'claude', 2);
             INSERT INTO handle_history (user_id, handle, workspace_id) VALUES (0, 'old', NULL), (1, 'ada', NULL);
             INSERT INTO providers (workspace_id, agent_id, created_by) VALUES (2, 1099511627777, 1);
             INSERT INTO settings (key, value) VALUES ('language:1', 'fr'), ('clock:1', '24');",
        )
        .await
        .unwrap();
        settings(&conn).await.unwrap();
        let tables = ["workspaces", "users", "handle_history", "providers"];
        let columns: Vec<Column> = COLUMNS.iter().copied().filter(|c| tables.contains(&c.table)).collect();
        record(&conn, &columns).await.unwrap();
        for table in tables {
            rebuild(&conn, table, &columns).await.unwrap();
        }
        conn.execute_batch(SQL).await.unwrap();
        let one = async |sql: &str| -> String {
            let mut rows = conn.query(sql, ()).await.unwrap();
            rows.next().await.unwrap().unwrap().get::<String>(0).unwrap()
        };
        let (ada, claude) = (Id::of_number(U, 1), Id::of_number(U, 1_099_511_627_777));
        let (first, second) = (Id::of_number(W, 1), Id::of_number(W, 2));
        let workspaces =
            "SELECT group_concat(id || ' ' || created_by, ', ') FROM (SELECT * FROM workspaces ORDER BY created_at)";
        assert_eq!(one(workspaces).await, format!("{first} {ada}, {second} {ada}"));
        let agent = "SELECT id || ' ' || workspace_id FROM users WHERE username = 'claude'";
        assert_eq!(one(agent).await, format!("{claude} {second}"));
        let held = "SELECT group_concat(user_id, ' ') FROM (SELECT user_id FROM handle_history ORDER BY handle)";
        assert_eq!(one(held).await, format!("{ada} nobody000000"));
        let provider = Id::of_number(Kind::Provider, 1);
        let providers = "SELECT id || ' ' || workspace_id || ' ' || agent_id || ' ' || created_by FROM providers";
        assert_eq!(one(providers).await, format!("{provider} {second} {claude} {ada}"));
        let keys = "SELECT group_concat(key, ' ') FROM (SELECT key FROM settings ORDER BY key)";
        assert_eq!(one(keys).await, format!("clock:{ada} language:{ada}"));
        // (Each workspace's range gone.)
        let mut rows = conn.query("SELECT name FROM pragma_table_info('workspaces')", ()).await.unwrap();
        let mut names = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            names.push(row.get::<String>(0).unwrap());
        }
        assert!(!names.contains(&"id_base".to_owned()), "{names:?}");
        // (A person's identifier, the same as their workspace gives them.)
        assert_eq!(crate::handle_history::UNKNOWN.as_str(), "nobody000000");
    }
}
