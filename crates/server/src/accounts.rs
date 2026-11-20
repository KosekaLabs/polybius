//! The installation's accounts (`accounts.db`): what belongs to Polybius on this server rather than to one workspace.
//! The people and the agents (each agent bound to one workspace), who is in which workspace and with what role there
//! (`head`, `member`, `agent`), the powers over the server (`admin`, `update`, `monitor`), the invites (each to one
//! workspace), the sessions, each person's devices and notification subscriptions, each person's own settings (their
//! language, how their commits are made), and the installation's settings (its port, updates, backups, builds).
//!
//! It is the one source of all that. Each workspace's database keeps a copy of what concerns its parties, so its own
//! queries keep working as they did with one workspace: a row in its `users` for each party (the same id, their role in
//! that workspace) and the server's grants. Nothing writes those copies but this module (`mirror`), from here.
//!
//! Its schema is its own list of migrations (`ACCOUNT_MIGRATIONS`), like a workspace's. It lives beside the workspaces:
//! `~/polybius/accounts.db` in the new layout, beside the database in the legacy one (both the data folder's
//! `accounts.db`). An installation from before it is adopted at its first start (`adopt`): the workspace there becomes
//! the installation's first (its ids from 0), every party keeps their id, and everything above comes over from its
//! database, which keeps its own copy for a version rolled back to.
//!
//! A workspace's own ids (channels, messages, files, pull requests, memories…) are unique across the installation:
//! workspace number `n` gives them from `(n - 1) · 2^40` (`ID_SPAN`), so an id from one never names anything in
//! another, and the installation can tell a channel's workspace by its number alone (`workspace_of_id`).

use polybius_protocol::{Id, Role, User};

use crate::{
    db::{Db, now},
    error::{ApiError, ApiResult},
    layout::Layout,
};

/// The file, in the data folder.
pub const FILE: &str = "accounts.db";

/// How many ids each workspace has for its own (`2^40`): workspace `n` starts at `(n - 1) · ID_SPAN`.
pub const ID_SPAN: i64 = 1 << 40;

/// The setting that says the installation adopted the workspace it found (written with the adoption, in one
/// transaction: an installation without it adopts again).
const ADOPTED: &str = "adopted";

/// Makes one, for each person, of the phones kept twice from before devices were matched by their signature: those of
/// one kind (a phone) and one name (`iPhone`, as their pages guessed it, or a name the person gave each). The oldest
/// stays, with its name and kind; it takes the others' browsers, the last time any was used, and the theme of the one
/// used last; the others go. (The time connected is kept by kind of device, not by device: it stays as it is.) Each
/// device's own id is noted among its browsers first. Run by migration 3, and again once a workspace's devices are
/// adopted.
macro_rules! phone_twins_made_one {
    () => {
        "
    INSERT OR IGNORE INTO device_keys (user_id, key, device_id, browser, signature, first_seen, last_seen)
        SELECT user_id, key, id, '', '', first_seen, last_active FROM devices;
    CREATE TABLE device_twins (gone INTEGER PRIMARY KEY, kept INTEGER NOT NULL);
    INSERT INTO device_twins (gone, kept)
        SELECT d.id, (SELECT k.id FROM devices k WHERE k.user_id = d.user_id AND k.kind = 'phone' AND k.name = d.name
                      ORDER BY k.first_seen, k.id LIMIT 1)
        FROM devices d WHERE d.kind = 'phone';
    DELETE FROM device_twins WHERE gone = kept;
    UPDATE devices SET
        theme = (SELECT r.theme FROM devices r WHERE r.user_id = devices.user_id AND r.kind = 'phone' AND r.name = devices.name
                 ORDER BY r.last_active DESC, r.id DESC LIMIT 1),
        mode = (SELECT r.mode FROM devices r WHERE r.user_id = devices.user_id AND r.kind = 'phone' AND r.name = devices.name
                ORDER BY r.last_active DESC, r.id DESC LIMIT 1),
        dark = (SELECT r.dark FROM devices r WHERE r.user_id = devices.user_id AND r.kind = 'phone' AND r.name = devices.name
                ORDER BY r.last_active DESC, r.id DESC LIMIT 1),
        last_active = (SELECT MAX(r.last_active) FROM devices r
                       WHERE r.user_id = devices.user_id AND r.kind = 'phone' AND r.name = devices.name)
        WHERE id IN (SELECT kept FROM device_twins);
    UPDATE device_keys SET device_id = (SELECT kept FROM device_twins WHERE gone = device_keys.device_id)
        WHERE device_id IN (SELECT gone FROM device_twins);
    DELETE FROM devices WHERE id IN (SELECT gone FROM device_twins);
    DROP TABLE device_twins;
    "
    };
}

/// The installation's schema, one step per entry, applied in order (never edited once released: a change is a new step).
pub const ACCOUNT_MIGRATIONS: &[&str] = &[
    // 1: the workspaces (their slug, their name, their folder in `workspaces/`, the first of their ids), the people and
    // agents (an agent's workspace; a person's username unique on the server, an agent's handle in its workspace), who
    // is in which workspace with what role, the powers over the server, the invites (each to a workspace), the sessions,
    // the devices, the notification subscriptions, and the settings (the installation's, and each person's own).
    "
    CREATE TABLE workspaces (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        slug TEXT NOT NULL UNIQUE,
        name TEXT NOT NULL,
        folder TEXT NOT NULL,
        id_base INTEGER NOT NULL,
        created_by INTEGER,
        created_at INTEGER NOT NULL,
        archived_at INTEGER
    );
    CREATE TABLE users (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        username TEXT NOT NULL,
        display_name TEXT NOT NULL,
        password_hash TEXT NOT NULL,
        is_agent INTEGER NOT NULL DEFAULT 0,
        workspace_id INTEGER,
        avatar INTEGER,
        github_login TEXT,
        github_id INTEGER,
        bio TEXT NOT NULL DEFAULT '',
        created_at INTEGER NOT NULL
    );
    CREATE UNIQUE INDEX people_by_username ON users(username) WHERE is_agent = 0;
    CREATE UNIQUE INDEX agents_by_handle ON users(workspace_id, username) WHERE is_agent = 1;
    CREATE TABLE workspace_members (
        workspace_id INTEGER NOT NULL,
        user_id INTEGER NOT NULL,
        role TEXT NOT NULL,
        joined_at INTEGER NOT NULL,
        PRIMARY KEY (workspace_id, user_id)
    );
    CREATE INDEX workspace_members_by_user ON workspace_members(user_id);
    CREATE TABLE grants (
        user_id INTEGER NOT NULL,
        power TEXT NOT NULL,
        granted_by INTEGER,
        granted_at INTEGER NOT NULL,
        PRIMARY KEY (user_id, power)
    );
    CREATE TABLE invites (
        token_hash TEXT PRIMARY KEY,
        workspace_id INTEGER NOT NULL,
        created_by INTEGER,
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        used_by INTEGER
    );
    CREATE TABLE sessions (
        token_hash TEXT PRIMARY KEY,
        user_id INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL
    );
    CREATE INDEX sessions_by_user ON sessions(user_id);
    CREATE TABLE devices (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        user_id INTEGER NOT NULL,
        key TEXT NOT NULL,
        name TEXT NOT NULL,
        kind TEXT NOT NULL,
        theme TEXT NOT NULL DEFAULT 'mono',
        mode TEXT NOT NULL DEFAULT 'system',
        dark INTEGER NOT NULL DEFAULT 0,
        first_seen INTEGER NOT NULL,
        last_active INTEGER NOT NULL
    );
    CREATE UNIQUE INDEX devices_by_key ON devices(user_id, key);
    CREATE TABLE push_subscriptions (
        endpoint TEXT PRIMARY KEY,
        user_id INTEGER NOT NULL,
        p256dh TEXT NOT NULL,
        auth TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE INDEX push_by_user ON push_subscriptions(user_id);
    CREATE TABLE settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    ",
    // 2: the model providers the agents working through OpenCode reach through the gateway (see `providers`): a
    // workspace's own, or shared by every workspace (no workspace), with its kind, name and address, its API key sealed
    // (`secrets`) and its last four characters; and what each agent asked of each provider, by day (requests, tokens in
    // and out).
    "
    CREATE TABLE providers (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        workspace_id INTEGER,
        name TEXT NOT NULL,
        kind TEXT NOT NULL,
        url TEXT NOT NULL,
        key_sealed TEXT,
        key_hint TEXT,
        created_by INTEGER,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE INDEX providers_by_workspace ON providers(workspace_id);
    CREATE TABLE provider_usage (
        agent_id INTEGER NOT NULL,
        provider_id INTEGER NOT NULL,
        day INTEGER NOT NULL,
        requests INTEGER NOT NULL DEFAULT 0,
        input_tokens INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (agent_id, provider_id, day)
    );
    ",
    // 3: one device for each a person uses, whatever the browser: each browser's id (several can be one device), with
    // which browser it is, the signature it last gave its device (see `devices::signature`), and when it was first seen
    // and last connected; and the phones kept twice before (Safari and the home-screen app on one iPhone) made one.
    concat!(
        "
    CREATE TABLE device_keys (
        user_id INTEGER NOT NULL,
        key TEXT NOT NULL,
        device_id INTEGER NOT NULL,
        browser TEXT NOT NULL DEFAULT '',
        signature TEXT NOT NULL DEFAULT '',
        first_seen INTEGER NOT NULL,
        last_seen INTEGER NOT NULL,
        PRIMARY KEY (user_id, key)
    );
    CREATE INDEX device_keys_by_device ON device_keys(device_id);
    ",
        phone_twins_made_one!()
    ),
    // 4: the passkeys people sign in with (`passkeys`): each one's id (base64url), whose it is, the handle its device
    // knows the account by, its public key (its COSE key, base64url) and algorithm, its counter, the name it is shown
    // by, when it was made and last used; and the recovery links heads make for someone who lost theirs (a token's hash,
    // for whom, by whom, when made, until when, when used).
    "
    CREATE TABLE passkeys (
        id TEXT PRIMARY KEY,
        user_id INTEGER NOT NULL,
        user_handle TEXT NOT NULL,
        public_key TEXT NOT NULL,
        alg INTEGER NOT NULL,
        sign_count INTEGER NOT NULL DEFAULT 0,
        name TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        last_used_at INTEGER
    );
    CREATE INDEX passkeys_by_user ON passkeys(user_id);
    CREATE TABLE recoveries (
        token_hash TEXT PRIMARY KEY,
        user_id INTEGER NOT NULL,
        created_by INTEGER,
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        used_at INTEGER
    );
    ",
];

/// The installation's settings, as a workspace's database kept them before (copied at the adoption): its port, its
/// updates, its backups, its builds, its push key, the invite printed at its start, the agents' conduct.
pub const INSTALLATION_SETTINGS: &[&str] = &[
    "port",
    "tailscale_port",
    "update_source",
    "update_follows",
    "update_announce",
    "deploy_channel",
    "deploy_branch",
    "backup_folder",
    "backup_keep",
    "backup_folder_layout",
    "builds_on",
    "builds_unused_days",
    "builds_limit_gb",
    "builds_last",
    "push_key_made",
    "startup_invite",
    "agent_conduct",
    "agent_conduct_text",
];

/// Each person's own settings, as a workspace's database kept them before (`<prefix><id>`): their language, how their
/// commits are made.
pub const PERSONAL_SETTINGS: &[&str] = &["language:", "commit_name:", "commit_email:", "sign_commits:", "agents_commit:"];

/// The powers over the server, kept here (a head's passing on of watching the server, `monitor_passed`, is its
/// workspace's).
pub const SERVER_POWERS: &[&str] = &[crate::access::ADMIN, crate::access::UPDATE, crate::access::MONITOR];

/// A workspace of the installation, as kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceRow {
    pub id: Id,
    pub slug: String,
    pub name: String,
    /// Its folder in the data folder's `workspaces/` (the new layout); empty for the legacy data folder.
    pub folder: String,
    /// The first of its own ids.
    pub id_base: Id,
    pub archived_at: Option<i64>,
}

const WORKSPACE_COLUMNS: &str = "id, slug, name, folder, id_base, archived_at";

fn workspace_from(row: &turso::Row) -> turso::Result<WorkspaceRow> {
    Ok(WorkspaceRow {
        id: row.get(0)?,
        slug: row.get(1)?,
        name: row.get(2)?,
        folder: row.get(3)?,
        id_base: row.get(4)?,
        archived_at: row.get(5)?,
    })
}

/// Opens the installation's accounts for the workspace laid out as `layout`, whose database `workspace` is open: made
/// and migrated, the workspace adopted if it was not yet (see `adopt`). Answers them, and that workspace's row.
pub async fn open(layout: &Layout, workspace: &Db) -> mabe::Result<(Db, WorkspaceRow)> {
    use mabe::Context;
    let path = layout.accounts();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context("Could not make the data folder.")?;
    }
    let accounts = Db::open_with(&path.to_string_lossy(), ACCOUNT_MIGRATIONS).await?;
    if crate::db::setting(&accounts, ADOPTED).await.context("Could not read the accounts.")?.is_none() {
        adopt(&accounts, workspace, layout).await.context("Could not adopt the workspace into the installation's accounts.")?;
    }
    let found = workspace_for_layout(&accounts, layout).await.context("Could not read the installation's workspaces.")?;
    let Some(row) = found else {
        mabe::bail!("The installation's accounts know no workspace in {}.", layout.root().display());
    };
    Ok((accounts, row))
}

/// The folder name a workspace laid out as `layout` has in the accounts: its folder in `workspaces/`, or none for the
/// legacy data folder.
fn folder_of(layout: &Layout) -> String {
    match layout {
        Layout::Legacy { .. } => String::new(),
        Layout::V2 { workspace, .. } => workspace.clone(),
    }
}

/// The workspace laid out as `layout`, as the accounts know it: by its folder (the legacy data folder's is the
/// installation's first workspace, wherever it moved to).
pub async fn workspace_for_layout(accounts: &Db, layout: &Layout) -> ApiResult<Option<WorkspaceRow>> {
    let folder = folder_of(layout);
    let all = workspaces(accounts).await?;
    if let Some(found) = all.iter().find(|w| w.folder == folder) {
        return Ok(Some(found.clone()));
    }
    // (The legacy data folder is always the installation's first workspace, the one adopted: back in it after it moved,
    // by `polybius layout undo` or a restore, its folder is noted as none again, or the server could not start.)
    if folder.is_empty() {
        let Some(first) = all.iter().find(|w| w.id_base == 0) else { return Ok(None) };
        accounts.conn().await.execute("UPDATE workspaces SET folder = '' WHERE id = ?1", [first.id]).await?;
        return Ok(Some(WorkspaceRow { folder, ..first.clone() }));
    }
    // (The first workspace, adopted in the legacy layout, then moved to the new one: its folder is noted now.)
    if let Some(first) = all.iter().find(|w| w.folder.is_empty()) {
        if !folder.is_empty() {
            accounts
                .conn()
                .await
                .execute("UPDATE workspaces SET folder = ?1 WHERE id = ?2", (folder.as_str(), first.id))
                .await?;
        }
        return Ok(Some(WorkspaceRow { folder, ..first.clone() }));
    }
    Ok(None)
}

/// Every workspace of the installation, the first first.
pub async fn workspaces(accounts: &Db) -> ApiResult<Vec<WorkspaceRow>> {
    let conn = accounts.conn().await;
    let mut rows = conn.query(format!("SELECT {WORKSPACE_COLUMNS} FROM workspaces ORDER BY id"), ()).await?;
    let mut all = Vec::new();
    while let Some(row) = rows.next().await? {
        all.push(workspace_from(&row)?);
    }
    Ok(all)
}

/// The workspace whose ids hold `id` (a channel's, a message's, a file's), by its number alone.
pub fn workspace_of_id(id: Id) -> Id {
    id.div_euclid(ID_SPAN) + 1
}

/// The workspaces `user` is in, with their role in each, the first first.
pub async fn memberships(accounts: &Db, user: Id) -> ApiResult<Vec<(WorkspaceRow, Role)>> {
    let all = workspaces(accounts).await?;
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT workspace_id, role FROM workspace_members WHERE user_id = ?1", [user]).await?;
    let mut found = Vec::new();
    while let Some(row) = rows.next().await? {
        let (workspace, role): (Id, String) = (row.get(0)?, row.get(1)?);
        if let Some(w) = all.iter().find(|w| w.id == workspace && w.archived_at.is_none()) {
            found.push((w.clone(), role_of(&role)));
        }
    }
    found.sort_by_key(|(w, _)| w.id);
    Ok(found)
}

/// A role as kept (`head`, `member`, `agent`); anything else is a member's.
pub fn role_of(id: &str) -> Role {
    match id {
        "head" => Role::Head,
        "agent" => Role::Agent,
        _ => Role::Member,
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The adoption.

/// The first workspace's slug, for the workspace laid out as `layout` whose database is `db`: its folder's name in the
/// new layout; in the legacy one its name's (`atlas` for "Atlas"), else `main`.
async fn first_slug(db: &Db, layout: &Layout) -> ApiResult<String> {
    if let Layout::V2 { workspace, .. } = layout {
        return Ok(workspace.clone());
    }
    let named = crate::db::setting(db, "space_name")
        .await?
        .or_else(|| std::env::var("POLYBIUS_WORKSPACE_NAME").or_else(|_| std::env::var("POLYBIUS_SPACE_NAME")).ok());
    Ok(named.and_then(|n| crate::layout::folder_slug(&n)).unwrap_or_else(|| "main".to_owned()))
}

/// Adopts the workspace laid out as `layout`, its database `db`, into the installation's new accounts, in one
/// transaction: it becomes the installation's first workspace (its ids from 0), and from its database come every
/// party (each keeping their id; a person's role there, an agent bound to it), the powers over the server, the
/// invites still open, the sessions, the devices, the notification subscriptions, each person's own settings and the
/// installation's settings. The workspace's database keeps all of it (for a version rolled back to), unread from now
/// on but for its copy of the parties and the grants (`mirror`).
pub async fn adopt(accounts: &Db, db: &Db, layout: &Layout) -> ApiResult<()> {
    let slug = first_slug(db, layout).await?;
    let name = crate::space::space(db).await?.name;
    let folder = folder_of(layout);
    let created = now();
    // What the workspace keeps, read first (one database's lock at a time).
    let users = read_rows(
        db,
        "SELECT id, username, display_name, password_hash, is_agent, avatar, github_login, github_id, bio, created_at, role
         FROM users ORDER BY id",
        11,
    )
    .await?;
    let grants = read_rows(db, "SELECT user_id, power, granted_by, granted_at FROM grants", 4).await?;
    let invites = read_rows(
        db,
        &format!(
            "SELECT token_hash, created_by, created_at, expires_at FROM invites WHERE used_by IS NULL AND expires_at > {created}"
        ),
        4,
    )
    .await?;
    let sessions = read_rows(
        db,
        &format!("SELECT token_hash, user_id, created_at, expires_at FROM sessions WHERE expires_at > {created}"),
        4,
    )
    .await?;
    let devices = read_rows(
        db,
        "SELECT id, user_id, key, name, kind, theme, mode, dark, first_seen, last_active FROM devices ORDER BY id",
        10,
    )
    .await?;
    let subscriptions = read_rows(db, "SELECT endpoint, user_id, p256dh, auth, created_at FROM push_subscriptions", 5).await?;
    let settings = read_rows(db, "SELECT key, value FROM settings", 2).await?;

    let conn = accounts.conn().await;
    conn.execute("BEGIN", ()).await?;
    let adopted = async {
        conn.execute(
            "INSERT INTO workspaces (id, slug, name, folder, id_base, created_by, created_at) VALUES (1, ?1, ?2, ?3, 0, NULL, ?4)",
            (slug.as_str(), name.as_str(), folder.as_str(), created),
        )
        .await?;
        for u in &users {
            let is_agent = u[4].as_integer().copied().unwrap_or(0) != 0;
            conn.execute(
                "INSERT OR IGNORE INTO users (id, username, display_name, password_hash, is_agent, workspace_id, avatar,
                 github_login, github_id, bio, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                turso::params_from_iter([
                    u[0].clone(),
                    u[1].clone(),
                    u[2].clone(),
                    u[3].clone(),
                    turso::Value::Integer(i64::from(is_agent)),
                    if is_agent { turso::Value::Integer(1) } else { turso::Value::Null },
                    u[5].clone(),
                    u[6].clone(),
                    u[7].clone(),
                    u[8].clone(),
                    u[9].clone(),
                ]),
            )
            .await?;
            let role = if is_agent {
                Role::Agent.id().to_owned()
            } else if u[10].as_text().is_some_and(|r| r == Role::Head.id()) {
                Role::Head.id().to_owned()
            } else {
                Role::Member.id().to_owned()
            };
            conn.execute(
                "INSERT OR IGNORE INTO workspace_members (workspace_id, user_id, role, joined_at) VALUES (1, ?1, ?2, ?3)",
                turso::params_from_iter([u[0].clone(), turso::Value::Text(role), u[9].clone()]),
            )
            .await?;
        }
        for g in grants.iter().filter(|g| g[1].as_text().is_some_and(|p| SERVER_POWERS.contains(&p.as_str()))) {
            conn.execute(
                "INSERT OR IGNORE INTO grants (user_id, power, granted_by, granted_at) VALUES (?1, ?2, ?3, ?4)",
                turso::params_from_iter(g.clone()),
            )
            .await?;
        }
        for i in &invites {
            conn.execute(
                "INSERT OR IGNORE INTO invites (token_hash, workspace_id, created_by, created_at, expires_at)
                 VALUES (?1, 1, ?2, ?3, ?4)",
                turso::params_from_iter(i.clone()),
            )
            .await?;
        }
        for s in &sessions {
            conn.execute(
                "INSERT OR IGNORE INTO sessions (token_hash, user_id, created_at, expires_at) VALUES (?1, ?2, ?3, ?4)",
                turso::params_from_iter(s.clone()),
            )
            .await?;
        }
        for d in &devices {
            conn.execute(
                "INSERT OR IGNORE INTO devices (id, user_id, key, name, kind, theme, mode, dark, first_seen, last_active)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                turso::params_from_iter(d.clone()),
            )
            .await?;
        }
        // (The workspace's phones kept twice, made one as migration 3 did for those already here.)
        conn.execute_batch(phone_twins_made_one!()).await?;
        for p in &subscriptions {
            conn.execute(
                "INSERT OR IGNORE INTO push_subscriptions (endpoint, user_id, p256dh, auth, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                turso::params_from_iter(p.clone()),
            )
            .await?;
        }
        for s in &settings {
            let key = s[0].as_text().cloned().unwrap_or_default();
            let moves = INSTALLATION_SETTINGS.contains(&key.as_str())
                || PERSONAL_SETTINGS.iter().any(|prefix| key.strip_prefix(prefix).is_some_and(|id| id.parse::<Id>().is_ok()));
            if moves {
                conn.execute("INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)", turso::params_from_iter(s.clone()))
                    .await?;
            }
        }
        conn.execute("INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)", (ADOPTED, created.to_string())).await?;
        Ok::<_, turso::Error>(())
    }
    .await;
    match adopted {
        Ok(()) => conn.execute("COMMIT", ()).await?,
        Err(e) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            return Err(e.into());
        }
    };
    drop(conn);
    tracing::info!(
        "The installation's accounts adopted the workspace {slug}: {} parties, {} sessions, {} devices.",
        users.len(),
        sessions.len(),
        devices.len()
    );
    Ok(())
}

/// Reads the rows a query answers, each its first `columns` values.
async fn read_rows(db: &Db, sql: &str, columns: usize) -> ApiResult<Vec<Vec<turso::Value>>> {
    let conn = db.conn().await;
    let mut rows = conn.query(sql, ()).await?;
    let mut all = Vec::new();
    while let Some(row) = rows.next().await? {
        let mut values = Vec::with_capacity(columns);
        for i in 0..columns {
            values.push(row.get_value(i)?);
        }
        all.push(values);
    }
    Ok(all)
}

/// Takes into the accounts the parties of the workspace `workspace` (its database `db`) that they do not know yet, with
/// their role there and their grants (what a workspace's database holds that its own code put there directly: a test's
/// people, say).
#[cfg(test)]
pub async fn take_in(state: &crate::AppState) -> ApiResult<()> {
    let (accounts, db, workspace) = (&state.accounts, &state.db, state.workspace.id);
    let users = read_rows(
        db,
        "SELECT id, username, display_name, password_hash, is_agent, avatar, github_login, github_id, bio, created_at, role
         FROM users ORDER BY id",
        11,
    )
    .await?;
    let grants = read_rows(db, "SELECT user_id, power, granted_by, granted_at FROM grants", 4).await?;
    let conn = accounts.conn().await;
    for u in &users {
        let is_agent = u[4].as_integer().copied().unwrap_or(0) != 0;
        conn.execute(
            "INSERT OR IGNORE INTO users (id, username, display_name, password_hash, is_agent, workspace_id, avatar,
             github_login, github_id, bio, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            turso::params_from_iter([
                u[0].clone(),
                u[1].clone(),
                u[2].clone(),
                u[3].clone(),
                turso::Value::Integer(i64::from(is_agent)),
                if is_agent { turso::Value::Integer(workspace) } else { turso::Value::Null },
                u[5].clone(),
                u[6].clone(),
                u[7].clone(),
                u[8].clone(),
                u[9].clone(),
            ]),
        )
        .await?;
        conn.execute(
            "INSERT OR REPLACE INTO workspace_members (workspace_id, user_id, role, joined_at) VALUES (?1, ?2, ?3, ?4)",
            turso::params_from_iter([turso::Value::Integer(workspace), u[0].clone(), u[10].clone(), u[9].clone()]),
        )
        .await?;
    }
    for g in grants.iter().filter(|g| g[1].as_text().is_some_and(|p| SERVER_POWERS.contains(&p.as_str()))) {
        conn.execute(
            "INSERT OR IGNORE INTO grants (user_id, power, granted_by, granted_at) VALUES (?1, ?2, ?3, ?4)",
            turso::params_from_iter(g.clone()),
        )
        .await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------------
// The workspaces' copies.

/// One party as the accounts keep them, with their role in a workspace.
#[derive(Clone, Debug)]
struct Party {
    id: Id,
    username: String,
    display_name: String,
    is_agent: bool,
    avatar: Option<i64>,
    github_login: Option<String>,
    github_id: Option<i64>,
    bio: String,
    created_at: i64,
    role: String,
}

const PARTY_COLUMNS: &str = "u.id, u.username, u.display_name, u.is_agent, u.avatar, u.github_login, u.github_id, u.bio,
    u.created_at, m.role";

fn party_from(row: &turso::Row) -> turso::Result<Party> {
    Ok(Party {
        id: row.get(0)?,
        username: row.get(1)?,
        display_name: row.get(2)?,
        is_agent: row.get::<i64>(3)? != 0,
        avatar: row.get(4)?,
        github_login: row.get(5)?,
        github_id: row.get(6)?,
        bio: row.get(7)?,
        created_at: row.get(8)?,
        role: row.get(9)?,
    })
}

/// The parties of `workspace`, as the accounts keep them (`only` one of them, if given).
async fn parties(accounts: &Db, workspace: Id, only: Option<Id>) -> ApiResult<Vec<Party>> {
    let conn = accounts.conn().await;
    let sql = format!(
        "SELECT {PARTY_COLUMNS} FROM users u JOIN workspace_members m ON m.user_id = u.id
         WHERE m.workspace_id = ?1 AND (?2 IS NULL OR u.id = ?2) ORDER BY u.id"
    );
    let mut rows = conn.query(sql, (workspace, only)).await?;
    let mut all = Vec::new();
    while let Some(row) = rows.next().await? {
        all.push(party_from(&row)?);
    }
    Ok(all)
}

/// Writes into a workspace's database (`db`, the workspace `workspace`) its copy of its parties (all of them, or the one
/// given) as the accounts keep them: their row in its `users`, with their role there. A party it has not seen yet is
/// added (with no password: those are the accounts'); one it has keeps what only it keeps (when they were last here,
/// whether they share their drafts live).
pub async fn mirror_parties(accounts: &Db, db: &Db, workspace: Id, only: Option<Id>) -> ApiResult<()> {
    let parties = parties(accounts, workspace, only).await?;
    let conn = db.conn().await;
    for p in parties {
        let mut rows = conn.query("SELECT 1 FROM users WHERE id = ?1", [p.id]).await?;
        let there = rows.next().await?.is_some();
        drop(rows);
        if there {
            conn.execute(
                "UPDATE users SET username = ?2, display_name = ?3, is_agent = ?4, avatar = ?5, github_login = ?6,
                 github_id = ?7, bio = ?8, role = ?9 WHERE id = ?1",
                (
                    p.id,
                    p.username.as_str(),
                    p.display_name.as_str(),
                    i64::from(p.is_agent),
                    p.avatar,
                    p.github_login.as_deref(),
                    p.github_id,
                    p.bio.as_str(),
                    p.role.as_str(),
                ),
            )
            .await?;
        } else {
            conn.execute(
                "INSERT INTO users (id, username, display_name, password_hash, is_agent, avatar, github_login, github_id,
                 bio, role, created_at) VALUES (?1, ?2, ?3, '!', ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                (
                    p.id,
                    p.username.as_str(),
                    p.display_name.as_str(),
                    i64::from(p.is_agent),
                    p.avatar,
                    p.github_login.as_deref(),
                    p.github_id,
                    p.bio.as_str(),
                    p.role.as_str(),
                    p.created_at,
                ),
            )
            .await?;
        }
    }
    Ok(())
}

/// Writes into a workspace's database its copy of the powers over the server, as the accounts keep them (a head's
/// passing on of watching the server, `monitor_passed`, is the workspace's own and stays).
pub async fn mirror_grants(accounts: &Db, db: &Db) -> ApiResult<()> {
    let grants = read_rows(accounts, "SELECT user_id, power, granted_by, granted_at FROM grants", 4).await?;
    let conn = db.conn().await;
    conn.execute("BEGIN", ()).await?;
    let copied = async {
        conn.execute("DELETE FROM grants WHERE power IN ('admin', 'update', 'monitor')", ()).await?;
        for g in &grants {
            conn.execute(
                "INSERT OR REPLACE INTO grants (user_id, power, granted_by, granted_at) VALUES (?1, ?2, ?3, ?4)",
                turso::params_from_iter(g.clone()),
            )
            .await?;
        }
        Ok::<_, turso::Error>(())
    }
    .await;
    match copied {
        Ok(()) => conn.execute("COMMIT", ()).await?,
        Err(e) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            return Err(e.into());
        }
    };
    Ok(())
}

// ---------------------------------------------------------------------------------------------------------------------
// People and agents.

/// A person's id and password's hash, by their username (agents never sign in).
pub async fn person_by_username(accounts: &Db, username: &str) -> ApiResult<Option<(Id, String)>> {
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT id, password_hash FROM users WHERE username = ?1 AND is_agent = 0", [username]).await?;
    Ok(match rows.next().await? {
        Some(row) => Some((row.get(0)?, row.get(1)?)),
        None => None,
    })
}

/// A person's password's hash, by their id.
pub async fn password_hash(accounts: &Db, user: Id) -> ApiResult<Option<String>> {
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT password_hash FROM users WHERE id = ?1 AND is_agent = 0", [user]).await?;
    Ok(match rows.next().await? {
        Some(row) => Some(row.get(0)?),
        None => None,
    })
}

/// Whether a person's username is taken on the server (by anyone but `except`), or a workspace's agent has it as its
/// handle.
pub async fn username_taken(accounts: &Db, username: &str, except: Option<Id>) -> ApiResult<bool> {
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT id FROM users WHERE username = ?1", [username]).await?;
    while let Some(row) = rows.next().await? {
        if Some(row.get::<Id>(0)?) != except {
            return Ok(true);
        }
    }
    Ok(false)
}

/// How many people the installation has.
pub async fn people_count(accounts: &Db) -> ApiResult<i64> {
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT COUNT(*) FROM users WHERE is_agent = 0", ()).await?;
    Ok(rows.next().await?.map(|r| r.get::<i64>(0)).transpose()?.unwrap_or(0))
}

/// How many people `workspace` has.
pub async fn people_count_in(accounts: &Db, workspace: Id) -> ApiResult<i64> {
    let conn = accounts.conn().await;
    let mut rows = conn
        .query(
            "SELECT COUNT(*) FROM workspace_members m JOIN users u ON u.id = m.user_id
             WHERE m.workspace_id = ?1 AND u.is_agent = 0",
            [workspace],
        )
        .await?;
    Ok(rows.next().await?.map(|r| r.get::<i64>(0)).transpose()?.unwrap_or(0))
}

/// What changes in a party's account (each if given).
#[derive(Clone, Debug, Default)]
pub struct Change<'a> {
    pub username: Option<&'a str>,
    pub display_name: Option<&'a str>,
    pub bio: Option<&'a str>,
    pub password_hash: Option<&'a str>,
    /// Their picture's version (`Some(None)`: none).
    pub avatar: Option<Option<i64>>,
    /// Their GitHub account, its login and number (`Some(None)`: unlinked).
    pub github: Option<Option<(&'a str, i64)>>,
}

/// Changes a party's account (see `Change`). The workspaces' copies are written by the caller (`Installation::mirror`).
pub async fn change(accounts: &Db, user: Id, change: Change<'_>) -> ApiResult<()> {
    let conn = accounts.conn().await;
    if let Some(username) = change.username {
        conn.execute("UPDATE users SET username = ?1 WHERE id = ?2", (username, user)).await?;
    }
    if let Some(name) = change.display_name {
        conn.execute("UPDATE users SET display_name = ?1 WHERE id = ?2", (name, user)).await?;
    }
    if let Some(bio) = change.bio {
        conn.execute("UPDATE users SET bio = ?1 WHERE id = ?2", (bio, user)).await?;
    }
    if let Some(hash) = change.password_hash {
        conn.execute("UPDATE users SET password_hash = ?1 WHERE id = ?2", (hash, user)).await?;
    }
    if let Some(avatar) = change.avatar {
        conn.execute("UPDATE users SET avatar = ?1 WHERE id = ?2", (avatar, user)).await?;
    }
    match change.github {
        Some(Some((login, id))) => {
            conn.execute("UPDATE users SET github_login = ?1, github_id = ?2 WHERE id = ?3", (login, id, user)).await?;
        }
        Some(None) => {
            conn.execute("UPDATE users SET github_login = NULL, github_id = NULL WHERE id = ?1", [user]).await?;
        }
        None => {}
    }
    Ok(())
}

/// Whether another account than `user` linked the GitHub account numbered `github_id`.
pub async fn github_taken(accounts: &Db, github_id: i64, user: Id) -> ApiResult<bool> {
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT 1 FROM users WHERE github_id = ?1 AND id <> ?2", (github_id, user)).await?;
    Ok(rows.next().await?.is_some())
}

/// Makes a person's account (an invite having been spent by the caller, in the same transaction if it is one) and puts
/// them in `workspace` with `role`. Answers their id.
pub async fn add_person(
    conn: &turso::Connection,
    username: &str,
    display_name: &str,
    password_hash: &str,
    workspace: Id,
    role: Role,
    created: i64,
) -> turso::Result<Id> {
    conn.execute(
        "INSERT INTO users (username, display_name, password_hash, is_agent, created_at) VALUES (?1, ?2, ?3, 0, ?4)",
        (username, display_name, password_hash, created),
    )
    .await?;
    let id = conn.last_insert_rowid();
    conn.execute(
        "INSERT OR REPLACE INTO workspace_members (workspace_id, user_id, role, joined_at) VALUES (?1, ?2, ?3, ?4)",
        (workspace, id, role.id(), created),
    )
    .await?;
    Ok(id)
}

/// Puts a party who has an account in `workspace` with `role` (or changes their role there).
pub async fn join(accounts: &Db, workspace: Id, user: Id, role: Role) -> ApiResult<()> {
    let conn = accounts.conn().await;
    let mut rows =
        conn.query("SELECT 1 FROM workspace_members WHERE workspace_id = ?1 AND user_id = ?2", (workspace, user)).await?;
    let there = rows.next().await?.is_some();
    drop(rows);
    if there {
        conn.execute(
            "UPDATE workspace_members SET role = ?3 WHERE workspace_id = ?1 AND user_id = ?2",
            (workspace, user, role.id()),
        )
        .await?;
    } else {
        conn.execute(
            "INSERT INTO workspace_members (workspace_id, user_id, role, joined_at) VALUES (?1, ?2, ?3, ?4)",
            (workspace, user, role.id(), now()),
        )
        .await?;
    }
    Ok(())
}

/// The agents of `workspace`, by id.
pub async fn agents_of(accounts: &Db, workspace: Id) -> ApiResult<Vec<Id>> {
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT id FROM users WHERE is_agent = 1 AND workspace_id = ?1 ORDER BY id", [workspace]).await?;
    let mut all = Vec::new();
    while let Some(row) = rows.next().await? {
        all.push(row.get(0)?);
    }
    Ok(all)
}

/// Makes the agent `username` of `workspace` (its name `display_name`), in it as an agent. Answers its id.
pub async fn add_agent(accounts: &Db, workspace: Id, username: &str, display_name: &str) -> ApiResult<Id> {
    let created = now();
    let conn = accounts.conn().await;
    conn.execute(
        "INSERT INTO users (username, display_name, password_hash, is_agent, workspace_id, created_at)
         VALUES (?1, ?2, '!', 1, ?3, ?4)",
        (username, display_name, workspace, created),
    )
    .await?;
    let id = conn.last_insert_rowid();
    conn.execute(
        "INSERT OR REPLACE INTO workspace_members (workspace_id, user_id, role, joined_at) VALUES (?1, ?2, 'agent', ?3)",
        (workspace, id, created),
    )
    .await?;
    Ok(id)
}

/// Takes the agent `agent` out of `workspace` for good (a head removed it): it is no longer a party there, its handle is
/// free again (it is kept as `<handle>~<id>`, which no one can choose), and the workspace's copy keeps its row, marked
/// removed, so its messages still show who wrote them.
pub async fn remove_agent(accounts: &Db, db: &Db, workspace: Id, agent: Id) -> ApiResult<()> {
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT username FROM users WHERE id = ?1 AND is_agent = 1", [agent]).await?;
    let Some(row) = rows.next().await? else { return Err(ApiError::NotFound("There is no such agent.".into())) };
    let handle: String = row.get(0)?;
    drop(rows);
    let kept = if handle.contains('~') { handle } else { format!("{handle}~{agent}") };
    conn.execute("DELETE FROM workspace_members WHERE workspace_id = ?1 AND user_id = ?2", (workspace, agent)).await?;
    conn.execute("UPDATE users SET username = ?2, workspace_id = NULL WHERE id = ?1", (agent, kept.as_str())).await?;
    drop(conn);
    db.conn()
        .await
        .execute("UPDATE users SET username = ?2, removed_at = ?3 WHERE id = ?1", (agent, kept.as_str(), now()))
        .await?;
    Ok(())
}

/// A party as the accounts keep them, with their role in `workspace` (else a member's), for an answer outside any
/// workspace's copy (signing in, say).
pub async fn user(accounts: &Db, workspace: Option<Id>, id: Id) -> ApiResult<Option<User>> {
    let conn = accounts.conn().await;
    let mut rows = conn
        .query(
            "SELECT u.id, u.username, u.display_name, u.is_agent, u.avatar, u.github_login, u.github_id, u.bio,
                    (SELECT role FROM workspace_members m WHERE m.user_id = u.id AND m.workspace_id = ?2),
                    (SELECT COUNT(*) FROM grants g WHERE g.user_id = u.id AND g.power IN ('admin', 'update'))
             FROM users u WHERE u.id = ?1",
            (id, workspace),
        )
        .await?;
    let Some(row) = rows.next().await? else { return Ok(None) };
    let is_agent = row.get::<i64>(3)? != 0;
    let role = if is_agent { Role::Agent } else { row.get::<Option<String>>(8)?.as_deref().map_or(Role::Member, role_of) };
    Ok(Some(User {
        id: row.get(0)?,
        username: row.get(1)?,
        display_name: row.get(2)?,
        role,
        is_agent,
        avatar: row.get(4)?,
        may_update: !is_agent && row.get::<i64>(9)? > 0,
        github_login: row.get(5)?,
        github_id: row.get(6)?,
        bio: row.get(7)?,
        removed: false,
    }))
}

// ---------------------------------------------------------------------------------------------------------------------
// Sessions and invites.

/// The person a session (by its token's hash) is open for, if it is.
pub async fn session_user(accounts: &Db, hash: &str) -> ApiResult<Option<Id>> {
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT user_id FROM sessions WHERE token_hash = ?1 AND expires_at > ?2", (hash, now())).await?;
    Ok(match rows.next().await? {
        Some(row) => Some(row.get(0)?),
        None => None,
    })
}

/// An invite still open (by its token's hash): its workspace.
pub async fn open_invite(accounts: &Db, hash: &str) -> ApiResult<Option<Id>> {
    let conn = accounts.conn().await;
    let mut rows = conn
        .query("SELECT workspace_id FROM invites WHERE token_hash = ?1 AND used_by IS NULL AND expires_at > ?2", (hash, now()))
        .await?;
    Ok(match rows.next().await? {
        Some(row) => Some(row.get(0)?),
        None => None,
    })
}

/// Makes the ids a new workspace's database gives start at its own (`id_base`): each table with ids of its own is told
/// it gave `id_base` last.
pub async fn seed_ids(db: &Db, id_base: Id) -> ApiResult<()> {
    if id_base == 0 {
        return Ok(());
    }
    let conn = db.conn().await;
    for table in ID_TABLES {
        let mut rows = conn.query("SELECT seq FROM sqlite_sequence WHERE name = ?1", [*table]).await?;
        let seq: Option<i64> = match rows.next().await? {
            Some(row) => Some(row.get(0)?),
            None => None,
        };
        drop(rows);
        match seq {
            Some(seq) if seq >= id_base => {}
            Some(_) => {
                conn.execute("UPDATE sqlite_sequence SET seq = ?2 WHERE name = ?1", (*table, id_base)).await?;
            }
            None => {
                conn.execute("INSERT INTO sqlite_sequence (name, seq) VALUES (?1, ?2)", (*table, id_base)).await?;
            }
        }
    }
    Ok(())
}

/// The tables of a workspace's database whose ids show outside it (each `AUTOINCREMENT`, so they follow its
/// `sqlite_sequence`).
const ID_TABLES: &[&str] = &["channels", "messages", "attachments", "pull_requests", "memories", "fonts"];

/// The error a request outside the workspaces one is in gets.
pub fn not_in_workspace() -> ApiError {
    ApiError::NotFound("You are not in this workspace.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a query counting rows answers.
    async fn count(db: &Db, sql: &str) -> i64 {
        let conn = db.conn().await;
        let mut rows = conn.query(sql, ()).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    /// A workspace's database shaped like one from before the accounts: Ada (head, admin), Bo (a member who may
    /// update and watch the server, passed on by Ada), Cy (a member who left no session), the agent; their sessions
    /// (one ended), invites (one open, one used, one past), devices, notification subscriptions, settings of the
    /// installation and of each person, channels, messages.
    async fn workspace_from_before(folder: &std::path::Path) {
        let path = folder.join("polybius.db");
        let db = Db::open(&path.to_string_lossy()).await.unwrap();
        let far = now() + 86_400_000;
        db.conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (username, display_name, password_hash, role, is_agent, avatar, github_login, github_id,
                                    bio, created_at)
                 VALUES ('ada', 'Ada', 'hash-ada', 'head', 0, 5, 'AdaR', 77, 'Runs it.', 1),
                        ('bo', 'Bo', 'hash-bo', 'member', 0, NULL, NULL, NULL, '', 2),
                        ('claude', 'Claude', '!', 'agent', 1, 9, NULL, NULL, 'The agent.', 3),
                        ('cy', 'Cy', 'hash-cy', 'member', 0, NULL, NULL, NULL, '', 4);
                 INSERT INTO grants (user_id, power, granted_by, granted_at)
                 VALUES (1, 'admin', NULL, 1), (2, 'update', 1, 2), (2, 'monitor_passed', 1, 3);
                 INSERT INTO sessions (token_hash, user_id, created_at, expires_at)
                 VALUES ('s-ada', 1, 1, {far}), ('s-bo', 2, 1, {far}), ('s-old', 4, 1, 2);
                 INSERT INTO invites (token_hash, created_by, created_at, expires_at, used_by)
                 VALUES ('i-open', 1, 1, {far}, NULL), ('i-used', 1, 1, {far}, 2), ('i-past', 1, 1, 2, NULL);
                 INSERT INTO devices (user_id, key, name, kind, theme, mode, dark, first_seen, last_active)
                 VALUES (1, 'ada-phone-key', 'iPhone', 'phone', 'clay', 'dark', 1, 1, 5),
                        (1, 'ada-app-key', 'iPhone', 'phone', 'rose', 'light', 0, 3, 9),
                        (2, 'bo-laptop-key', 'Mac', 'laptop', 'mono', 'system', 0, 1, 6);
                 INSERT INTO push_subscriptions (endpoint, user_id, p256dh, auth, created_at)
                 VALUES ('https://push.example/ada', 1, 'p', 'a', 1);
                 INSERT INTO settings (key, value)
                 VALUES ('space_name', 'Atlas'), ('update_source', '/srv/polybius.git'), ('update_follows', 'dev'),
                        ('backup_folder', '/backup'), ('port', '4444'), ('builds_on', '1'), ('language:2', 'fr'),
                        ('commit_name:1', 'Ada R.'), ('agent_name', 'Claude'), ('agent_reads_own_channels', '0');
                 INSERT INTO channels (kind, name, display_name, created_by, created_at)
                 VALUES ('channel', 'polybius', 'Polybius', 1, 10), ('direct', '', '', 1, 11);
                 INSERT INTO members (channel_id, user_id, joined_at, role)
                 VALUES (1, 1, 10, 'lead'), (1, 2, 10, 'member'), (1, 3, 10, 'member'), (2, 1, 11, 'member'),
                        (2, 3, 11, 'member');
                 INSERT INTO messages (channel_id, author_id, body, created_at) VALUES (1, 1, 'Hello.', 12);"
            ))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_installation_from_before_is_adopted_whole() {
        let folder = std::env::temp_dir().join(format!("polybius-adoption-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        workspace_from_before(&folder).await;
        let state = crate::open_workspace(Layout::legacy(&folder)).await.unwrap();
        let accounts = &state.accounts;
        // The workspace is the installation's first, named from its name, its ids from 0.
        assert_eq!(
            workspaces(accounts).await.unwrap(),
            [WorkspaceRow {
                id: 1,
                slug: "atlas".into(),
                name: "Atlas".into(),
                folder: String::new(),
                id_base: 0,
                archived_at: None
            }]
        );
        assert_eq!(*state.workspace, crate::workspaces::Here { id: 1, slug: "atlas".into(), id_base: 0 });
        // Everyone kept their id, their password, their picture and their GitHub link; the agent is the workspace's.
        let ada = user(accounts, Some(1), 1).await.unwrap().unwrap();
        assert_eq!((ada.username.as_str(), ada.role, ada.avatar, ada.github_id), ("ada", Role::Head, Some(5), Some(77)));
        assert_eq!(person_by_username(accounts, "ada").await.unwrap(), Some((1, "hash-ada".into())));
        assert_eq!(person_by_username(accounts, "claude").await.unwrap(), None, "an agent never signs in");
        assert_eq!(agents_of(accounts, 1).await.unwrap(), [3]);
        let roles: Vec<(Id, Role)> = {
            let mut found = Vec::new();
            for id in 1..=4 {
                found.push((id, memberships(accounts, id).await.unwrap()[0].1));
            }
            found
        };
        assert_eq!(roles, [(1, Role::Head), (2, Role::Member), (3, Role::Agent), (4, Role::Member)]);
        // The powers over the server come over; a head's passing on stays the workspace's.
        assert_eq!(count(accounts, "SELECT COUNT(*) FROM grants").await, 2);
        assert_eq!(count(accounts, "SELECT COUNT(*) FROM grants WHERE power = 'monitor_passed'").await, 0);
        let powers =
            crate::access::powers(&state.db, &crate::auth::user_by_id(&state.db, 2).await.unwrap().unwrap()).await.unwrap();
        assert!(powers.may_update && powers.may_monitor && !powers.admin);
        // The sessions still open, the invite still open, the devices and subscriptions.
        assert_eq!(session_user(accounts, "s-ada").await.unwrap(), Some(1));
        assert_eq!(session_user(accounts, "s-old").await.unwrap(), None);
        assert_eq!(open_invite(accounts, "i-open").await.unwrap(), Some(1));
        assert_eq!(count(accounts, "SELECT COUNT(*) FROM invites").await, 1);
        assert_eq!(count(accounts, "SELECT COUNT(*) FROM devices WHERE user_id = 1 AND key = 'ada-phone-key'").await, 1);
        // (Ada's iPhone, kept twice before, by Safari and the home-screen app: one device, the oldest, with both.)
        assert_eq!(count(accounts, "SELECT COUNT(*) FROM devices WHERE user_id = 1").await, 1);
        assert_eq!(
            count(
                accounts,
                "SELECT COUNT(*) FROM device_keys k, devices d WHERE k.device_id = d.id AND d.key = 'ada-phone-key'
                 AND d.last_active = 9 AND d.theme = 'rose'"
            )
            .await,
            2
        );
        assert_eq!(count(accounts, "SELECT COUNT(*) FROM push_subscriptions").await, 1);
        // The installation's settings and each person's own, not the workspace's.
        let setting = |key: &'static str| async move { crate::db::setting(accounts, key).await.unwrap() };
        assert_eq!(setting("update_source").await.as_deref(), Some("/srv/polybius.git"));
        assert_eq!(setting("port").await.as_deref(), Some("4444"));
        assert_eq!(setting("backup_folder").await.as_deref(), Some("/backup"));
        assert_eq!(setting("language:2").await.as_deref(), Some("fr"));
        assert_eq!(setting("commit_name:1").await.as_deref(), Some("Ada R."));
        assert_eq!(setting("agent_name").await, None);
        assert_eq!(setting("space_name").await, None);
        // The workspace's database keeps its own (a version rolled back to reads it), its parties as they were.
        assert_eq!(crate::db::setting(&state.db, "update_source").await.unwrap().as_deref(), Some("/srv/polybius.git"));
        let kept = crate::auth::user_where(&state.db, "id = ?1", 2).await.unwrap().unwrap();
        assert_eq!(kept.1, "hash-bo");
        assert_eq!(crate::auth::all_users(&state.db).await.unwrap().len(), 4);
        // A session opens the workspace for its person; a second start adopts nothing again.
        assert_eq!(crate::auth::session_person(&state, "s-bo").await.unwrap().map(|u| u.id), Some(2));
        drop(state);
        let state = crate::open_workspace(Layout::legacy(&folder)).await.unwrap();
        assert_eq!(count(&state.accounts, "SELECT COUNT(*) FROM users").await, 4);
        assert_eq!(count(&state.accounts, "SELECT COUNT(*) FROM workspaces").await, 1);
        assert_eq!(count(&state.accounts, "SELECT COUNT(*) FROM workspace_members").await, 4);
        drop(state);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn the_legacy_folder_finds_the_first_workspace_after_a_move_undone() {
        let folder = std::env::temp_dir().join(format!("polybius-undone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let accounts = Db::open_with(&folder.join(FILE).to_string_lossy(), ACCOUNT_MIGRATIONS).await.unwrap();
        accounts
            .conn()
            .await
            .execute_batch(
                "INSERT INTO workspaces (id, slug, name, folder, id_base, created_at) VALUES (1, 'atlas', 'Atlas', '', 0, 1);
                 INSERT INTO workspaces (id, slug, name, folder, id_base, created_at)
                 VALUES (2, 'second', 'Second', 'second', 1099511627776, 2);",
            )
            .await
            .unwrap();
        let legacy = Layout::legacy(folder.join("polybius-data"));
        let moved = Layout::v2(folder.join(".polybius"), folder.join("polybius"), "atlas", "claude", None);
        // Moved: its folder is noted.
        assert_eq!(workspace_for_layout(&accounts, &moved).await.unwrap().map(|w| (w.id, w.folder)), Some((1, "atlas".into())));
        // Put back (`polybius layout undo`): the legacy folder is still the first workspace, and noted so again.
        let back = workspace_for_layout(&accounts, &legacy).await.unwrap().unwrap();
        assert_eq!((back.id, back.folder.as_str()), (1, ""));
        assert_eq!(workspaces(&accounts).await.unwrap()[0].folder, "");
        // And moved again.
        assert_eq!(workspace_for_layout(&accounts, &moved).await.unwrap().map(|w| w.id), Some(1));
        drop(accounts);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn a_workspace_after_the_first_numbers_from_its_own_range() {
        let folder = std::env::temp_dir().join(format!("polybius-id-range-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let db = Db::open(&folder.join("workspace.db").to_string_lossy()).await.unwrap();
        seed_ids(&db, ID_SPAN).await.unwrap();
        // (Again: nothing changes.)
        seed_ids(&db, ID_SPAN).await.unwrap();
        db.conn()
            .await
            .execute_batch(
                "INSERT INTO channels (kind, name, created_by, created_at) VALUES ('channel', 'one', 1, 0);
                 INSERT INTO messages (channel_id, author_id, body, created_at) VALUES (1, 1, 'Hi.', 0);",
            )
            .await
            .unwrap();
        assert_eq!(count(&db, "SELECT MAX(id) FROM channels").await, ID_SPAN + 1);
        assert_eq!(count(&db, "SELECT MAX(id) FROM messages").await, ID_SPAN + 1);
        assert_eq!(workspace_of_id(ID_SPAN + 1), 2);
        assert_eq!(workspace_of_id(42), 1);
        drop(db);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
