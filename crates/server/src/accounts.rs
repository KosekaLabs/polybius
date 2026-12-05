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
//! the data folder's `accounts.db` (`~/polybius/accounts.db`). At its first start, the workspace it opens with becomes
//! the installation's first (see `first_workspace`).
//!
//! Everything is named by an identifier (`polybius_protocol::Id`), drawn at random: unique across the installation, so
//! that one from a workspace never names anything in another.

use polybius_protocol::{Id, Role, User};

use crate::{
    db::{Db, RowIds, Step, now},
    error::{ApiError, ApiResult},
    layout::Layout,
};

/// The file, in the data folder.
pub const FILE: &str = "accounts.db";

/// Makes one, for each person, of the phones kept twice from before devices were matched by their signature: those of
/// one kind (a phone) and one name (`iPhone`, as their pages guessed it, or a name the person gave each). The oldest
/// stays, with its name and kind; it takes the others' browsers, the last time any was used, and the theme of the one
/// used last; the others go. (The time connected is kept by kind of device, not by device: it stays as it is.) Each
/// device's own id is noted among its browsers first. Run by migration 3.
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
pub const ACCOUNT_MIGRATIONS: &[Step] = &[
    // 1: the workspaces (their slug, their name, their folder in `workspaces/`, the first of their ids), the people and
    // agents (an agent's workspace; a person's username unique on the server, an agent's handle in its workspace), who
    // is in which workspace with what role, the powers over the server, the invites (each to a workspace), the sessions,
    // the devices, the notification subscriptions, and the settings (the installation's, and each person's own).
    Step::Sql("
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
    "),
    // 2: the model providers the agents working through an API reach through the gateway (see `providers`): a
    // workspace's own, or shared by every workspace (no workspace), with its kind, name and address, its API key sealed
    // (`secrets`) and its last four characters; and what each agent asked of each provider, by day (requests, tokens in
    // and out).
    Step::Sql("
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
    "),
    // 3: one device for each a person uses, whatever the browser: each browser's id (several can be one device), with
    // which browser it is, the signature it last gave its device (see `devices::signature`), and when it was first seen
    // and last connected; and the phones kept twice before (Safari and the home-screen app on one iPhone) made one.
    Step::Sql(concat!(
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
    )),
    // 4: the passkeys people sign in with (`passkeys`): each one's id (base64url), whose it is, the handle its device
    // knows the account by, its public key (its COSE key, base64url) and algorithm, its counter, the name it is shown
    // by, when it was made and last used; and the recovery links heads make for someone who lost theirs (a token's hash,
    // for whom, by whom, when made, until when, when used).
    Step::Sql("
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
    "),
    // 5: nobody signs in with a password (each account has its passkeys: migration 4), so the hash kept of one goes.
    Step::Sql("
    ALTER TABLE users DROP COLUMN password_hash;
    "),
    // 6: what the suggestions in the message box (see `suggest`) asked of each provider for each person, in each
    // workspace, by day (requests, tokens in and out).
    Step::Sql("
    CREATE TABLE suggestion_usage (
        workspace_id INTEGER NOT NULL,
        user_id INTEGER NOT NULL,
        provider_id INTEGER NOT NULL,
        day INTEGER NOT NULL,
        requests INTEGER NOT NULL DEFAULT 0,
        input_tokens INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (workspace_id, user_id, provider_id, day)
    );
    "),
    // 7: the handles renamed a while ago, still their party's until a time (see `mentions`): a person's (no
    // workspace), or an agent's in its workspace.
    Step::Sql("
    CREATE TABLE retired_handles (
        handle TEXT NOT NULL,
        user_id INTEGER NOT NULL,
        workspace_id INTEGER,
        until INTEGER NOT NULL
    );
    CREATE INDEX retired_handles_by_handle ON retired_handles(handle);
    "),
    // 8: the suggestions in the message box are no model's any more (see `suggest`): what they asked of the providers
    // (migration 6) goes.
    Step::Sql("
    DROP TABLE suggestion_usage;
    "),
    // 9: each model provider is one agent's own (see `providers::own`): the agent it is for. Those of before, which the
    // agents' settings named (several agents sometimes one), are given to them as the server starts (`providers::settle`).
    Step::Sql("
    ALTER TABLE providers ADD COLUMN agent_id INTEGER;
    CREATE INDEX providers_by_agent ON providers(agent_id);
    "),
    // 10: at most one provider for each agent, whoever sets it up at once: the one it used (its first) stays, any other
    // goes, and a unique index (only over the agents' rows: those of before have none until settled) replaces the
    // plain one.
    Step::Sql("
    DELETE FROM providers WHERE agent_id IS NOT NULL AND id > (SELECT MIN(p.id) FROM providers p
        WHERE p.workspace_id = providers.workspace_id AND p.agent_id = providers.agent_id);
    DROP INDEX providers_by_agent;
    CREATE UNIQUE INDEX providers_one_per_agent ON providers(workspace_id, agent_id) WHERE agent_id IS NOT NULL;
    "),
    // 11: a handle given up is free for anyone at once (see `mentions`): the handles renamed a while ago (migration 7)
    // hold nothing for their party any more (only when each was given up is read, by `handle_history::settle`). Their
    // table stays, rows and all, for the version before brought back onto this data: an update run by the deploy code
    // of before records no backup, so its rollback puts the program back alone, on the data as it is, and an older
    // version opens newer data without a word (`Db::open` runs what it lacks and refuses nothing; only an update's
    // rehearsal refuses data newer than its version), then reads this table. A later migration drops it, once every
    // rollback restores the update's backup.
    Step::Sql(""),
    // 12: which party held which handle, from when until when (see `handle_history`): a handle given up is free for
    // anyone at once, and what was made under it stays its holder's then. Its rows of what came before are brought in
    // at every start (`handle_history::settle`), as is whatever a version before did on this data: `guessed`, a row
    // whose end no record told (a later known time replaces it), `from_creation`, the handle the account was made
    // with, written as it was (what was made under it before is theirs too), `workspace_id`, the workspace of the
    // agent who held it (none: a person's): an agent's handle is its workspace's alone, so agents of two workspaces
    // may hold one at once, and `seen`, the last start that saw a row held still (they held it at least until then,
    // should a version before change it with nothing recorded). The renames recorded before (migration 7) stay as they
    // are: what each start reads to bring in when a handle was given up.
    Step::Sql("
    CREATE TABLE handle_history (
        user_id INTEGER NOT NULL,
        handle TEXT NOT NULL,
        since INTEGER NOT NULL,
        until INTEGER,
        guessed INTEGER NOT NULL DEFAULT 0,
        from_creation INTEGER NOT NULL DEFAULT 0,
        workspace_id INTEGER,
        seen INTEGER
    );
    CREATE INDEX handle_history_by_handle ON handle_history(handle);
    CREATE INDEX handle_history_by_user ON handle_history(user_id);
    "),
    // 13: the workspaces' slugs under way to their new ones (see `workspace_moves`): each workspace renamed, its slug
    // before and after, and when, written in the same transaction as its new slug and removed once its addresses
    // followed in every workspace, so that a move a stop or a failure cut short is finished later.
    Step::Sql("
    CREATE TABLE workspace_moves (
        id INTEGER PRIMARY KEY,
        workspace_id INTEGER NOT NULL,
        from_slug TEXT NOT NULL,
        to_slug TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    "),
    // 14: each person and agent, workspace, device, model provider and workspace's move named by an identifier, never
    // by a number; each workspace's range of ids gone: see `renumber::accounts`.
    Step::Prepared(crate::renumber::accounts::prepare, crate::renumber::accounts::SQL),
    // 15: the transcription's busy file gone (the model stays loaded whatever else runs, see `transcribe::worker`): the
    // path the command line named, if any, forgotten.
    Step::Sql("
    DELETE FROM settings WHERE key = 'transcription_card_busy_file';
    "),
];

/// The powers over the server, kept here.
pub const SERVER_POWERS: &[&str] = &[crate::access::ADMIN, crate::access::UPDATE];

/// A workspace of the installation, as kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceRow {
    pub id: Id,
    pub slug: String,
    pub name: String,
    /// Its folder in the data folder's `workspaces/`.
    pub folder: String,
    /// When it was made: the installation's first was made first.
    pub created_at: i64,
    pub archived_at: Option<i64>,
}

const WORKSPACE_COLUMNS: &str = "id, slug, name, folder, created_at, archived_at";

fn workspace_from(row: &turso::Row) -> turso::Result<WorkspaceRow> {
    Ok(WorkspaceRow {
        id: row.id(0)?,
        slug: row.get(1)?,
        name: row.get(2)?,
        folder: row.get(3)?,
        created_at: row.get(4)?,
        archived_at: row.get(5)?,
    })
}

/// Opens the installation's accounts for the workspace laid out as `layout`, whose database `workspace` is open: made
/// and migrated, that workspace made their first if they have none yet (see `first_workspace`). Answers them, and that
/// workspace's row. Never made anew where a rollback left anything (see `rollback::left_aside`): missing there, they
/// were moved, and new ones would hide every account.
pub async fn open(layout: &Layout, workspace: &Db) -> mabe::Result<(Db, WorkspaceRow)> {
    use mabe::Context;
    let path = layout.accounts();
    if !path.exists() && crate::rollback::left_aside(layout.data()) {
        mabe::bail!(
            "The installation's accounts ({}) are missing, and a rollback left its journal or what it set aside \
             (.rolled-back-…) in {}: they are not made anew. Put them back from there, or from a backup, first.",
            path.display(),
            layout.data().display()
        );
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context("Could not make the data folder.")?;
    }
    let accounts = Db::open_with(&path.to_string_lossy(), ACCOUNT_MIGRATIONS).await?;
    if workspaces(&accounts).await.context("Could not read the installation's workspaces.")?.is_empty() {
        first_workspace(&accounts, workspace, layout).await.context("Could not make the installation's first workspace.")?;
    }
    let found = workspace_for_layout(&accounts, layout).await.context("Could not read the installation's workspaces.")?;
    let Some(row) = found else {
        mabe::bail!("The installation's accounts know no workspace in {}.", layout.root().display());
    };
    Ok((accounts, row))
}

/// The workspace laid out as `layout`, as the accounts know it: by its folder in `workspaces/`.
pub async fn workspace_for_layout(accounts: &Db, layout: &Layout) -> ApiResult<Option<WorkspaceRow>> {
    Ok(workspaces(accounts).await?.into_iter().find(|w| w.folder == layout.workspace()))
}

/// Every workspace of the installation, the first first.
pub async fn workspaces(accounts: &Db) -> ApiResult<Vec<WorkspaceRow>> {
    let conn = accounts.conn().await;
    let mut rows = conn.query(format!("SELECT {WORKSPACE_COLUMNS} FROM workspaces ORDER BY created_at, id"), ()).await?;
    let mut all = Vec::new();
    while let Some(row) = rows.next().await? {
        all.push(workspace_from(&row)?);
    }
    Ok(all)
}

/// The workspaces `user` is in, with their role in each, the first first.
pub async fn memberships(accounts: &Db, user: Id) -> ApiResult<Vec<(WorkspaceRow, Role)>> {
    let all = workspaces(accounts).await?;
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT workspace_id, role FROM workspace_members WHERE user_id = ?1", [user]).await?;
    let mut roles = std::collections::HashMap::new();
    while let Some(row) = rows.next().await? {
        roles.insert(row.id(0)?, role_of(&row.get::<String>(1)?));
    }
    let live = all.into_iter().filter(|w| w.archived_at.is_none());
    Ok(live.filter_map(|w| Some((roles.get(&w.id).copied()?, w))).map(|(role, w)| (w, role)).collect())
}

/// A role as kept (`head`, `member`, `agent`); anything else is a member's.
pub fn role_of(id: &str) -> Role {
    match id {
        "head" => Role::Head,
        "agent" => Role::Agent,
        _ => Role::Member,
    }
}

/// Makes the workspace laid out as `layout`, its database `db`, the first of an installation that has none yet: its
/// name the workspace's own, its slug its name's, its folder the layout's, its identifier the one the first workspace
/// always had (`Id::of_number`: what installations made before identifiers numbered 1).
async fn first_workspace(accounts: &Db, db: &Db, layout: &Layout) -> ApiResult<()> {
    let name = crate::space::space(db).await?.name;
    let slug = crate::workspaces::slug_of(&name);
    accounts
        .conn()
        .await
        .execute(
            "INSERT INTO workspaces (id, slug, name, folder, created_by, created_at) VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
            (Id::of_number(polybius_protocol::Kind::Workspace, 1), slug.as_str(), name.as_str(), layout.workspace(), now()),
        )
        .await?;
    tracing::info!("The workspace {slug} is the installation's first.");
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
        "SELECT id, username, display_name, is_agent, avatar, github_login, github_id, bio, created_at, role
         FROM users ORDER BY created_at, id",
        10,
    )
    .await?;
    let grants = read_rows(db, "SELECT user_id, power, granted_by, granted_at FROM grants", 4).await?;
    let conn = accounts.conn().await;
    for u in &users {
        let is_agent = u[3].as_integer().copied().unwrap_or(0) != 0;
        conn.execute(
            "INSERT OR IGNORE INTO users (id, username, display_name, is_agent, workspace_id, avatar, github_login,
             github_id, bio, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            turso::params_from_iter([
                u[0].clone(),
                u[1].clone(),
                u[2].clone(),
                turso::Value::Integer(i64::from(is_agent)),
                if is_agent { workspace.into() } else { turso::Value::Null },
                u[4].clone(),
                u[5].clone(),
                u[6].clone(),
                u[7].clone(),
                u[8].clone(),
            ]),
        )
        .await?;
        conn.execute(
            "INSERT OR REPLACE INTO workspace_members (workspace_id, user_id, role, joined_at) VALUES (?1, ?2, ?3, ?4)",
            turso::params_from_iter([workspace.into(), u[0].clone(), u[9].clone(), u[8].clone()]),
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
        id: row.id(0)?,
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
         WHERE m.workspace_id = ?1 AND (?2 IS NULL OR u.id = ?2) ORDER BY u.created_at, u.id"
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
/// added; one it has keeps what only it keeps (when they were last here, whether they share their drafts live).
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
                "INSERT INTO users (id, username, display_name, is_agent, avatar, github_login, github_id, bio, role,
                 created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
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

/// Writes into a workspace's database its copy of the powers over the server, as the accounts keep them.
pub async fn mirror_grants(accounts: &Db, db: &Db) -> ApiResult<()> {
    let grants = read_rows(accounts, "SELECT user_id, power, granted_by, granted_at FROM grants", 4).await?;
    let conn = db.conn().await;
    conn.execute("BEGIN", ()).await?;
    let copied = async {
        conn.execute("DELETE FROM grants WHERE power IN ('admin', 'update')", ()).await?;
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

/// A person's id, by their username (an agent is no person).
pub async fn person_by_username(accounts: &Db, username: &str) -> ApiResult<Option<Id>> {
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT id FROM users WHERE username = ?1 AND is_agent = 0", [username]).await?;
    Ok(match rows.next().await? {
        Some(row) => Some(row.id(0)?),
        None => None,
    })
}

/// Whether a person's username is taken on the server (by anyone but `except`), or a workspace's agent has it as its
/// handle. One given up is free at once.
pub async fn username_taken(accounts: &Db, username: &str, except: Option<Id>) -> ApiResult<bool> {
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT id FROM users WHERE username = ?1", [username]).await?;
    while let Some(row) = rows.next().await? {
        if Some(row.id(0)?) != except {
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
    /// Their picture's version (`Some(None)`: none).
    pub avatar: Option<Option<i64>>,
    /// Their GitHub account, its login and number (`Some(None)`: unlinked).
    pub github: Option<Option<(&'a str, i64)>>,
}

/// Changes a party's account (see `Change`), all of it or nothing. The workspaces' copies are written by the caller
/// (`Installation::mirror`).
pub async fn change(accounts: &Db, user: Id, change: Change<'_>) -> ApiResult<()> {
    let conn = accounts.conn().await;
    conn.execute("BEGIN", ()).await?;
    let changed = async {
        if let Some(username) = change.username {
            let mut rows = conn.query("SELECT username FROM users WHERE id = ?1", [user]).await?;
            let old: Option<String> = rows.next().await?.map(|r| r.get(0)).transpose()?;
            drop(rows);
            conn.execute("UPDATE users SET username = ?1 WHERE id = ?2", (username, user)).await?;
            if let Some(old) = old {
                crate::handle_history::changed(&conn, user, &old, username, now()).await?;
            }
        }
        if let Some(name) = change.display_name {
            conn.execute("UPDATE users SET display_name = ?1 WHERE id = ?2", (name, user)).await?;
        }
        if let Some(bio) = change.bio {
            conn.execute("UPDATE users SET bio = ?1 WHERE id = ?2", (bio, user)).await?;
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
        Ok::<_, turso::Error>(())
    }
    .await;
    match changed {
        Ok(()) => conn.execute("COMMIT", ()).await?,
        Err(e) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            return Err(e.into());
        }
    };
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
    workspace: Id,
    role: Role,
    created: i64,
) -> turso::Result<Id> {
    let id = crate::ids::new();
    conn.execute(
        "INSERT INTO users (id, username, display_name, is_agent, created_at) VALUES (?1, ?2, ?3, 0, ?4)",
        (id, username, display_name, created),
    )
    .await?;
    crate::handle_history::taken(conn, id, username, created, None).await?;
    conn.execute(
        "INSERT OR REPLACE INTO workspace_members (workspace_id, user_id, role, joined_at) VALUES (?1, ?2, ?3, ?4)",
        (workspace, id, role.id(), created),
    )
    .await?;
    Ok(id)
}

/// Puts a party who has an account in `workspace` with `role` (or changes their role there). An agent belongs to one
/// workspace only, the one it was made in: it is refused in any other (and anywhere, once removed).
pub async fn join(accounts: &Db, workspace: Id, user: Id, role: Role) -> ApiResult<()> {
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT is_agent, workspace_id FROM users WHERE id = ?1", [user]).await?;
    if let Some(row) = rows.next().await?
        && row.get::<i64>(0)? != 0
        && row.id_if_any(1)? != Some(workspace)
    {
        return Err(ApiError::Forbidden("An agent belongs to one workspace only: it cannot join another.".into()));
    }
    drop(rows);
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

/// Whether an agent of any workspace of the installation goes by `handle` (lowercase).
pub async fn agent_handle_taken(accounts: &Db, handle: &str) -> ApiResult<bool> {
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT 1 FROM users WHERE username = ?1 AND is_agent = 1", [handle]).await?;
    Ok(rows.next().await?.is_some())
}

/// The agents of `workspace`, by id.
pub async fn agents_of(accounts: &Db, workspace: Id) -> ApiResult<Vec<Id>> {
    let conn = accounts.conn().await;
    let mut rows =
        conn.query("SELECT id FROM users WHERE is_agent = 1 AND workspace_id = ?1 ORDER BY created_at, id", [workspace]).await?;
    let mut all = Vec::new();
    while let Some(row) = rows.next().await? {
        all.push(row.id(0)?);
    }
    Ok(all)
}

/// Makes the agent `username` of `workspace` (its name `display_name`), in it as an agent. Answers its id.
pub async fn add_agent(accounts: &Db, workspace: Id, username: &str, display_name: &str) -> ApiResult<Id> {
    let created = now();
    let conn = accounts.conn().await;
    conn.execute("BEGIN", ()).await?;
    let made = async {
        let id = crate::ids::new();
        conn.execute(
            "INSERT INTO users (id, username, display_name, is_agent, workspace_id, created_at) VALUES (?1, ?2, ?3, 1, ?4, ?5)",
            (id, username, display_name, workspace, created),
        )
        .await?;
        crate::handle_history::taken(&conn, id, username, created, Some(workspace)).await?;
        conn.execute(
            "INSERT OR REPLACE INTO workspace_members (workspace_id, user_id, role, joined_at) VALUES (?1, ?2, 'agent', ?3)",
            (workspace, id, created),
        )
        .await?;
        Ok::<_, turso::Error>(id)
    }
    .await;
    match made {
        Ok(id) => {
            conn.execute("COMMIT", ()).await?;
            Ok(id)
        }
        Err(e) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            Err(e.into())
        }
    }
}

/// Takes the agent `agent` out of `workspace` for good (a head removed it): it is no longer a party there, its handle is
/// free again (it is kept as `<handle>~<id>`, which no one can choose; what it made under its handle stays its own, see
/// `handle_history`), and the workspace's copy keeps its row, marked removed, so its messages still show who wrote them.
pub async fn remove_agent(accounts: &Db, db: &Db, workspace: Id, agent: Id) -> ApiResult<()> {
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT username FROM users WHERE id = ?1 AND is_agent = 1", [agent]).await?;
    let Some(row) = rows.next().await? else { return Err(ApiError::NotFound("There is no such agent.".into())) };
    let handle: String = row.get(0)?;
    drop(rows);
    let kept = if handle.contains('~') { handle.clone() } else { format!("{handle}~{agent}") };
    let at = now();
    conn.execute("BEGIN", ()).await?;
    let taken_out = async {
        conn.execute("DELETE FROM workspace_members WHERE workspace_id = ?1 AND user_id = ?2", (workspace, agent)).await?;
        // (Its rows told first, while its account still says its workspace.)
        crate::handle_history::changed(&conn, agent, &handle, &kept, at).await?;
        conn.execute("UPDATE users SET username = ?2, workspace_id = NULL WHERE id = ?1", (agent, kept.as_str())).await?;
        Ok::<_, turso::Error>(())
    }
    .await;
    match taken_out {
        Ok(()) => conn.execute("COMMIT", ()).await?,
        Err(e) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            return Err(e.into());
        }
    };
    drop(conn);
    db.conn()
        .await
        .execute("UPDATE users SET username = ?2, removed_at = ?3 WHERE id = ?1", (agent, kept.as_str(), at))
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
        id: row.id(0)?,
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
        Some(row) => Some(row.id(0)?),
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
        Some(row) => Some(row.id(0)?),
        None => None,
    })
}

/// The error a request outside the workspaces one is in gets.
pub fn not_in_workspace() -> ApiError {
    ApiError::NotFound("You are not in this workspace.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{provider, w};

    /// No account, workspace or anything of theirs is named by a number once the accounts are migrated (see
    /// `db::numbered_columns`): what is listed holds no record's name (the day a use is counted for, GitHub's number for
    /// someone, the old numbers kept to say which identifier replaced each).
    #[tokio::test]
    async fn nothing_in_the_accounts_is_named_by_a_number() {
        let folder = std::env::temp_dir().join(format!("polybius-accounts-numbered-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let db = Db::open_with(&folder.join(FILE).to_string_lossy(), ACCOUNT_MIGRATIONS).await.unwrap();
        let named_by_no_record = ["legacy_ids.number", "provider_usage.day", "users.github_id"];
        assert_eq!(crate::db::numbered_columns(&db).await, named_by_no_record);
        drop(db);
        let _ = std::fs::remove_dir_all(&folder);
    }

    /// What a query counting rows answers.
    async fn count(db: &Db, sql: &str) -> i64 {
        let conn = db.conn().await;
        let mut rows = conn.query(sql, ()).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    #[tokio::test]
    async fn the_workspace_an_installation_starts_with_is_its_first() {
        let folder = std::env::temp_dir().join(format!("polybius-first-workspace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let layout = Layout::new(folder.join(".polybius"), &folder, "atlas", "claude");
        // Never made anew where a rollback left what it set aside: the accounts missing were moved by it.
        let aside = layout.data().join(".rolled-back-2026-12-01-000000");
        std::fs::create_dir_all(&aside).unwrap();
        let refused = crate::open_workspace(layout.clone()).await.err().unwrap().to_string();
        assert!(refused.contains("not made anew"), "{refused}");
        assert!(!layout.accounts().exists());
        std::fs::remove_dir(&aside).unwrap();
        let state = crate::open_workspace(layout.clone()).await.unwrap();
        // Its name the workspace's own, its slug its name's, its folder the layout's, the first workspace's identifier.
        let name = crate::space::space(&state.db).await.unwrap().name;
        let slug = crate::workspaces::slug_of(&name);
        let made = workspaces(&state.accounts).await.unwrap();
        let created_at = made[0].created_at;
        let first = WorkspaceRow { id: w(1), slug: slug.clone(), name, folder: "atlas".into(), created_at, archived_at: None };
        assert_eq!(made, [first]);
        assert_eq!((state.workspace.id, state.workspace.slug()), (w(1), slug));
        // A second start makes none again.
        drop(state);
        let state = crate::open_workspace(layout).await.unwrap();
        assert_eq!(count(&state.accounts, "SELECT COUNT(*) FROM workspaces").await, 1);
        drop(state);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn the_hash_of_a_password_goes_and_the_accounts_stay() {
        let folder = std::env::temp_dir().join(format!("polybius-no-password-hash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(FILE).to_string_lossy().into_owned();
        // The accounts from before migration 5: Ada, Bo, and an agent since removed for good.
        let older = Db::open_with_before(&path, ACCOUNT_MIGRATIONS, 5).await.unwrap();
        older
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, password_hash, is_agent, created_at)
                 VALUES ('ada', 'Ada', '', 0, 1), ('bo', 'Bo', '', 0, 2);
                 INSERT INTO users (username, display_name, password_hash, is_agent, workspace_id, created_at)
                 VALUES ('claude', 'Claude', '!', 1, 1, 3);
                 DELETE FROM users WHERE username = 'claude';",
            )
            .await
            .unwrap();
        drop(older);
        let accounts = Db::open_with(&path, ACCOUNT_MIGRATIONS).await.unwrap();
        assert_eq!(person_by_username(&accounts, "bo").await.unwrap(), Some(crate::ids::u(2)));
        assert_eq!(people_count(&accounts).await.unwrap(), 2);
        let conn = accounts.conn().await;
        assert!(conn.query("SELECT password_hash FROM users", ()).await.is_err());
        // An identifier is still never given twice (not even the one of the agent removed), and a username still taken
        // once.
        let cy = add_person(&conn, "cy", "Cy", w(1), Role::Member, 4).await.unwrap();
        assert!(![1, 2, 3].map(crate::ids::u).contains(&cy));
        assert!(add_person(&conn, "cy", "Cy", w(1), Role::Member, 5).await.is_err());
        drop(conn);
        let claude = add_agent(&accounts, w(1), "claude", "Claude").await.unwrap();
        assert!(![1, 2, 3].map(crate::ids::u).contains(&claude) && claude != cy);
        drop(accounts);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn an_agent_has_at_most_one_provider() {
        let folder = std::env::temp_dir().join(format!("polybius-one-provider-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(FILE).to_string_lossy().into_owned();
        // Before migration 10: an agent given two (two heads at once), another one, and two of before (no agent).
        let older = Db::open_with_before(&path, ACCOUNT_MIGRATIONS, 10).await.unwrap();
        // (Each value as SQL writes it: numbers before identifiers, identifiers quoted after.)
        let row = |id: &str, workspace: &str, agent: &str| {
            format!(
                "INSERT INTO providers (id, workspace_id, agent_id, name, kind, url, created_by, created_at, updated_at)
                 VALUES ({id}, {workspace}, {agent}, 'P', 'ollama', 'http://127.0.0.1:11434/v1', NULL, 0, 0);"
            )
        };
        let rows = [
            row("1", "1", "7"),
            row("2", "1", "7"),
            row("3", "1", "8"),
            row("4", "2", "7"),
            row("5", "1", "NULL"),
            row("6", "1", "NULL"),
        ];
        older.conn().await.execute_batch(&rows.concat()).await.unwrap();
        drop(older);
        let accounts = Db::open_with(&path, ACCOUNT_MIGRATIONS).await.unwrap();
        let ids = async || {
            let conn = accounts.conn().await;
            let mut rows = conn.query("SELECT id FROM providers", ()).await.unwrap();
            let mut ids = std::collections::HashSet::new();
            while let Some(row) = rows.next().await.unwrap() {
                ids.insert(row.id(0).unwrap());
            }
            ids
        };
        let providers = |numbers: &[i64]| numbers.iter().map(|n| provider(*n)).collect();
        assert_eq!(ids().await, providers(&[1, 3, 4, 5, 6]), "its first stays");
        // A second for the same agent is refused; one of before (no agent) is not.
        let conn = accounts.conn().await;
        let quoted = |id: Id| format!("'{id}'");
        let (one, two) = (quoted(w(1)), quoted(w(2)));
        let p = |n| quoted(provider(n));
        assert!(conn.execute_batch(&row(&p(7), &one, &quoted(crate::ids::u(8)))).await.is_err());
        conn.execute_batch(&row(&p(8), &one, "NULL")).await.unwrap();
        conn.execute_batch(&row(&p(9), &two, &quoted(crate::ids::u(8)))).await.unwrap();
        let taken = conn.execute("UPDATE providers SET agent_id = ?1 WHERE id = ?2", (crate::ids::u(7), provider(8)));
        assert!(taken.await.is_err());
        drop(conn);
        assert_eq!(ids().await, providers(&[1, 3, 4, 5, 6, 8, 9]));
        drop(accounts);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn a_handle_held_before_is_free_once_migrated() {
        let folder = std::env::temp_dir().join(format!("polybius-handles-free-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(FILE).to_string_lossy().into_owned();
        // Before migration 11: Bo, once @bo, is @bob, and @bo was kept as still his for a while.
        let older = Db::open_with_before(&path, ACCOUNT_MIGRATIONS, 11).await.unwrap();
        older
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, is_agent, created_at) VALUES ('bob', 'Bo', 0, 1);
                 INSERT INTO retired_handles (handle, user_id, workspace_id, until) VALUES ('bo', 1, NULL, 9999999999999);",
            )
            .await
            .unwrap();
        drop(older);
        let accounts = Db::open_with(&path, ACCOUNT_MIGRATIONS).await.unwrap();
        assert!(!username_taken(&accounts, "bo", None).await.unwrap());
        assert!(username_taken(&accounts, "bob", None).await.unwrap());
        // (The table stays, rows and all, for the version before, brought back onto this data by a rollback with no
        // backup to restore: it reads it.)
        let mut kept = accounts.conn().await.query("SELECT handle FROM retired_handles", ()).await.unwrap();
        assert_eq!(kept.next().await.unwrap().unwrap().get::<String>(0).unwrap(), "bo");
        drop(kept);
        drop(accounts);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn the_handles_held_before_and_through_a_rollback_are_brought_in_at_start() {
        let folder = std::env::temp_dir().join(format!("polybius-handle-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(FILE).to_string_lossy().into_owned();
        // Before migration 12: Ada; Bo, once @b, then @bo (each kept a while: 30 days past each rename), now @bob; the
        // agent Aria removed at 6500, its handle since taken by another agent made at 7000; the agent Eve removed, when
        // no workspace served says; the agent Cy, made at 500 as @y and renamed @x at 6000 with nothing recorded, once
        // the agent Di, made at 100 as @x, was removed at 5000.
        let older = Db::open_with_before(&path, ACCOUNT_MIGRATIONS, 12).await.unwrap();
        let month = 30 * 24 * 60 * 60 * 1000_i64;
        older
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, is_agent, workspace_id, created_at) VALUES
                    (1, 'ada', 'Ada', 0, NULL, 1000), (2, 'bob', 'Bo', 0, NULL, 2000), (3, 'aria~3', 'Aria', 1, NULL, 1500),
                    (4, 'aria', 'Aria', 1, 1, 7000), (5, 'eve~5', 'Eve', 1, NULL, 1600), (6, 'x', 'Cy', 1, 1, 500),
                    (7, 'x~7', 'Di', 1, NULL, 100);
                 INSERT INTO retired_handles (handle, user_id, workspace_id, until) VALUES
                    ('b', 2, NULL, {}), ('bo', 2, NULL, {});",
                3000 + month,
                5000 + month
            ))
            .await
            .unwrap();
        drop(older);
        let accounts = Db::open_with(&path, ACCOUNT_MIGRATIONS).await.unwrap();
        // Each row: whose, the handle, since, until, whether from the account's making, whether its end was guessed, and
        // the agent's workspace.
        type Row = (Id, String, i64, Option<i64>, bool, bool, Option<Id>);
        type Given<'a> = (i64, &'a str, i64, Option<i64>, bool, bool, Option<i64>);
        // (In a fixed order: by whose, then since.)
        let order = |a: &Row, b: &Row| crate::ids::fixed_order(&a.0, &b.0).then(a.2.cmp(&b.2));
        let held = async || {
            let mut rows = accounts
                .conn()
                .await
                .query("SELECT user_id, handle, since, until, from_creation, guessed, workspace_id FROM handle_history", ())
                .await
                .unwrap();
            let mut held: Vec<Row> = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                held.push((
                    row.id(0).unwrap(),
                    row.get(1).unwrap(),
                    row.get(2).unwrap(),
                    row.get(3).unwrap(),
                    row.get::<i64>(4).unwrap() == 1,
                    row.get::<i64>(5).unwrap() == 1,
                    row.id_if_any(6).unwrap(),
                ));
            }
            held.sort_by(order);
            held
        };
        // (The parties by their numbers before identifiers, no one's as 0; the workspace as 1.)
        let rows = |rows: &[Given]| -> Vec<Row> {
            let mut rows: Vec<Row> = rows
                .iter()
                .map(|(user, handle, since, until, first, guessed, workspace)| {
                    let user = if *user == 0 { crate::handle_history::UNKNOWN } else { crate::ids::u(*user) };
                    (user, (*handle).to_owned(), *since, *until, *first, *guessed, workspace.map(crate::ids::w))
                })
                .collect();
            rows.sort_by(order);
            rows
        };
        let (u, w) = (crate::ids::u, crate::ids::w);
        // The removed agents, and their workspaces, as the workspaces' own data tell them.
        let mut removed = std::collections::HashMap::from([(u(3), 6500), (u(7), 5000)]);
        let homes = std::collections::HashMap::from([(u(3), w(1)), (u(5), w(1)), (u(7), w(1))]);
        assert_eq!(crate::handle_history::reconcile(&accounts, &removed, &homes, &[], 10_000).await.unwrap(), 8);
        // (Each party's first row begun as their account was made, but not as the handle it was made with: nothing
        // tells it, no signing key of theirs, so what was made under it before is no one's. Each agent's rows in its
        // workspace, the agent Aria (4) from what its rows said once its account no longer says it. A handle someone
        // took when nothing recorded, after another gave it up, is no one's from then, or from the taker's account's
        // making, until now: nothing tells when they took it.)
        let expected = [
            (0, "x", 5000, Some(10_000), false, false, Some(1)),
            (0, "aria", 7000, Some(10_000), false, false, Some(1)),
            (1, "ada", 1000, None, false, false, None),
            (2, "b", 2000, Some(3000), false, false, None),
            (2, "bo", 3000, Some(5000), false, false, None),
            (2, "bob", 5000, None, false, false, None),
            (3, "aria", 1500, Some(6500), false, false, Some(1)),
            (3, "aria~3", 6500, None, false, false, Some(1)),
            (4, "aria", 10_000, None, false, false, Some(1)),
            // (Until now, as no removal is known: a guess.)
            (5, "eve", 1600, Some(10_000), false, true, Some(1)),
            (5, "eve~5", 10_000, None, false, false, Some(1)),
            // (Di's removal is known, Cy's rename is not: Cy took @x after Di gave it up, as far as anyone knows, so not
            // as its account was made, and when is not known.)
            (6, "x", 10_000, None, false, false, Some(1)),
            (7, "x", 100, Some(5000), false, false, Some(1)),
            (7, "x~7", 5000, None, false, false, Some(1)),
        ];
        assert_eq!(held().await, rows(&expected));
        // Again, nothing changes.
        assert_eq!(crate::handle_history::reconcile(&accounts, &removed, &homes, &[], 11_000).await.unwrap(), 0);
        assert_eq!(held().await, rows(&expected));
        // A rollback, and the version before at work on this data, writing no row: Ada renamed @adele at 12000 (by a
        // version that still records renames), Bo renamed @bobby (by one that does not), the agent Aria (4) removed at
        // 13000, and a person made @aria at 14000.
        accounts
            .conn()
            .await
            .execute_batch(&format!(
                "UPDATE users SET username = 'adele' WHERE id = '{ada}';
                 INSERT INTO retired_handles (handle, user_id, workspace_id, until) VALUES ('ada', '{ada}', NULL, {until});
                 UPDATE users SET username = 'bobby' WHERE id = '{bo}';
                 UPDATE users SET username = 'aria~4', workspace_id = NULL WHERE id = '{aria}';
                 INSERT INTO users (id, username, display_name, is_agent, workspace_id, created_at) VALUES
                    ('{person}', 'aria', 'Aria', 0, NULL, 14000);",
                ada = u(1),
                bo = u(2),
                aria = u(4),
                person = u(8),
                until = 12_000 + month
            ))
            .await
            .unwrap();
        removed.insert(u(4), 13_000);
        assert_eq!(crate::handle_history::reconcile(&accounts, &removed, &homes, &[], 20_000).await.unwrap(), 5);
        let expected = [
            (0, "x", 5000, Some(10_000), false, false, Some(1)),
            (0, "aria", 7000, Some(10_000), false, false, Some(1)),
            // (The person took @aria after the agent's removal, when is not known.)
            (0, "aria", 14_000, Some(20_000), false, false, None),
            (1, "ada", 1000, Some(12_000), false, false, None),
            (1, "adele", 12_000, None, false, false, None),
            (2, "b", 2000, Some(3000), false, false, None),
            (2, "bo", 3000, Some(5000), false, false, None),
            // (Renamed with nothing recorded: held until now, as far as anyone knows.)
            (2, "bob", 5000, Some(20_000), false, true, None),
            (2, "bobby", 20_000, None, false, false, None),
            (3, "aria", 1500, Some(6500), false, false, Some(1)),
            (3, "aria~3", 6500, None, false, false, Some(1)),
            (4, "aria", 10_000, Some(13_000), false, false, Some(1)),
            (4, "aria~4", 13_000, None, false, false, Some(1)),
            (5, "eve", 1600, Some(10_000), false, true, Some(1)),
            (5, "eve~5", 10_000, None, false, false, Some(1)),
            (6, "x", 10_000, None, false, false, Some(1)),
            (7, "x", 100, Some(5000), false, false, Some(1)),
            (7, "x~7", 5000, None, false, false, Some(1)),
            (8, "aria", 20_000, None, false, false, None),
        ];
        assert_eq!(held().await, rows(&expected));
        assert_eq!(crate::handle_history::reconcile(&accounts, &removed, &homes, &[], 21_000).await.unwrap(), 0);
        // What a later start knows puts right what was guessed: Eve's removal at 8000, read once its workspace can be;
        // and the rename Gil made at 4000, from @g, recorded by the version before, though a row was written for him
        // before a start brought it in (his rename at 21500, by this version, his account then held to have been @gil
        // since it was made).
        accounts
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, is_agent, workspace_id, created_at) VALUES
                    ('{gil}', 'gill', 'Gil', 0, NULL, 1000);
                 INSERT INTO handle_history (user_id, handle, since, until) VALUES
                    ('{gil}', 'gil', 1000, 21500), ('{gil}', 'gill', 21500, NULL);
                 INSERT INTO retired_handles (handle, user_id, workspace_id, until) VALUES ('g', '{gil}', NULL, {until});",
                gil = u(9),
                until = 4000 + month
            ))
            .await
            .unwrap();
        removed.insert(u(5), 8000);
        assert_eq!(crate::handle_history::reconcile(&accounts, &removed, &homes, &[], 22_000).await.unwrap(), 2);
        let put_right: Vec<_> = held().await.into_iter().filter(|h| h.0 == u(5) || h.0 == u(9)).collect();
        let expected = [
            (5, "eve", 1600, Some(8000), false, false, Some(1)),
            (5, "eve~5", 8000, None, false, false, Some(1)),
            (9, "g", 1000, Some(4000), false, false, None),
            (9, "gil", 4000, Some(21_500), false, false, None),
            (9, "gill", 21_500, None, false, false, None),
        ];
        assert_eq!(put_right, rows(&expected));
        assert_eq!(crate::handle_history::reconcile(&accounts, &removed, &homes, &[], 23_000).await.unwrap(), 0);
        // From then on, every change is kept as it is made.
        let cy = add_person(&*accounts.conn().await, "cy", "Cy", w(1), Role::Member, 30_000).await.unwrap();
        change(&accounts, cy, Change { username: Some("cyd"), ..Default::default() }).await.unwrap();
        let cy_held: Vec<(String, bool, bool)> = crate::handle_history::all(&accounts)
            .await
            .unwrap()
            .into_iter()
            .filter(|h| h.user == cy)
            .map(|h| (h.handle, h.until.is_none(), h.at_creation))
            .collect();
        assert_eq!(cy_held, [("cy".to_owned(), false, true), ("cyd".to_owned(), true, false)]);
        drop(accounts);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn what_the_signing_keys_tell_is_brought_in_once() {
        use crate::handle_history::{Sign, UNKNOWN};
        let folder = std::env::temp_dir().join(format!("polybius-handle-signs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(FILE).to_string_lossy().into_owned();
        // Before migration 12: Cy, made at 1000 as @zed (her first key says so), is @cyd; Bo, made at 5000 as @bo (his
        // first key says so), is @zed; Ada, made at 500, was renamed @ann at 4000, as recorded.
        let older = Db::open_with_before(&path, ACCOUNT_MIGRATIONS, 12).await.unwrap();
        older
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, is_agent, workspace_id, created_at) VALUES
                    (1, 'cyd', 'Cy', 0, NULL, 1000), (2, 'zed', 'Bo', 0, NULL, 5000), (3, 'ann', 'Ada', 0, NULL, 500);
                 INSERT INTO retired_handles (handle, user_id, workspace_id, until) VALUES ('ada', 3, NULL, {});",
                4000 + 30 * 24 * 60 * 60 * 1000_i64
            ))
            .await
            .unwrap();
        drop(older);
        let accounts = Db::open_with(&path, ACCOUNT_MIGRATIONS).await.unwrap();
        let signs = [
            Sign { user: crate::ids::u(1), handle: "zed".into(), at: 1010, first: true },
            Sign { user: crate::ids::u(2), handle: "bo".into(), at: 5020, first: true },
        ];
        // Each row: whose, the handle, since, until, whether its end was guessed, whether from the account's making, and
        // when a start last saw it held.
        type Row = (Id, String, i64, Option<i64>, bool, bool, Option<i64>);
        // (In a fixed order: by whose, then the handle, then since.)
        let order = |a: &Row, b: &Row| crate::ids::fixed_order(&a.0, &b.0).then_with(|| (&a.1, a.2).cmp(&(&b.1, b.2)));
        let held = async || {
            let conn = accounts.conn().await;
            let mut rows = conn
                .query("SELECT user_id, handle, since, until, guessed, from_creation, seen FROM handle_history", ())
                .await
                .unwrap();
            let mut held: Vec<Row> = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                held.push((
                    row.id(0).unwrap(),
                    row.get(1).unwrap(),
                    row.get(2).unwrap(),
                    row.get(3).unwrap(),
                    row.get::<i64>(4).unwrap() == 1,
                    row.get::<i64>(5).unwrap() == 1,
                    row.get(6).unwrap(),
                ));
            }
            held.sort_by(order);
            held
        };
        let expected = |seen: i64| -> Vec<Row> {
            let mut rows: Vec<Row> = [
                (UNKNOWN, "zed", 5000, Some(NOW), false, false, None),
                (crate::ids::u(1), "cyd", 1011, None, false, false, Some(seen)),
                (crate::ids::u(1), "zed", 1000, Some(1011), true, true, None),
                (crate::ids::u(2), "bo", 5000, Some(NOW), true, true, None),
                (crate::ids::u(2), "zed", NOW, None, false, false, Some(seen)),
                (crate::ids::u(3), "ada", 500, Some(4000), false, false, None),
                (crate::ids::u(3), "ann", 4000, None, false, false, Some(seen)),
            ]
            .into_iter()
            .map(|(user, handle, since, until, guessed, first, seen)| (user, handle.to_owned(), since, until, guessed, first, seen))
            .collect();
            rows.sort_by(order);
            rows
        };
        const NOW: i64 = 100_000_000;
        let (none, homes) = (std::collections::HashMap::new(), std::collections::HashMap::new());
        let reconcile = |at| crate::handle_history::reconcile(&accounts, &none, &homes, &signs, at);
        assert_eq!(reconcile(NOW).await.unwrap(), 4);
        assert_eq!(held().await, expected(NOW));
        // Each later start changes nothing but when it saw the handles held now.
        for later in [NOW, NOW + 1000, NOW + 86_400_000] {
            assert_eq!(reconcile(later).await.unwrap(), 0, "at {later}");
            assert_eq!(held().await, expected(later), "at {later}");
        }
        drop(accounts);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn the_handles_renamed_before_stay_what_each_start_reads() {
        let (state, data, users) = crate::deploy::tests::people("handles-kept-before").await;
        let (ada, bo) = (&users[0], &users[1]);
        let aria = add_agent(&state.accounts, state.workspace.id, "aria", "Aria").await.unwrap();
        mirror_parties(&state.accounts, &state.db, state.workspace.id, Some(aria)).await.unwrap();
        // As the version before left them, the agent made long ago and no row written for it: Bo's @bob, the agent's
        // @ari, @zed someone's still (Bo's, given up as he gave up @bob, which nothing tells he held then), each given up
        // a day ago and kept 30 days.
        let day = 24 * 60 * 60 * 1000;
        let until = now() - day + 30 * day;
        state
            .accounts
            .conn()
            .await
            .execute_batch(&format!(
                "UPDATE users SET created_at = 0 WHERE id = '{aria}';
                 DELETE FROM handle_history WHERE user_id = '{aria}';
                 INSERT INTO retired_handles (handle, user_id, workspace_id, until) VALUES
                    ('bob', '{bo}', NULL, {until}), ('ari', '{aria}', '{here}', {until}), ('zed', '{bo}', NULL, {until}),
                    ('anc', '{ada}', NULL, {anc})",
                bo = bo.id,
                ada = ada.id,
                here = state.workspace.id,
                anc = 1 + 30 * day,
            ))
            .await
            .unwrap();
        let kept = || async {
            let conn = state.accounts.conn().await;
            let mut rows = conn.query("SELECT handle FROM retired_handles ORDER BY handle", ()).await.unwrap();
            let mut all = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                all.push(row.get::<String>(0).unwrap());
            }
            all
        };
        // Whatever happens to the handles they name, before a start reads them and after, they stay: what a start
        // brings in from (the version a rollback brings back reads none of them).
        let all = ["anc", "ari", "bob", "zed"];
        let di = add_person(&*state.accounts.conn().await, "di", "Di", state.workspace.id, Role::Member, now()).await.unwrap();
        change(&state.accounts, di, Change { username: Some("bob"), ..Default::default() }).await.unwrap();
        assert_eq!(kept().await, all);
        change(&state.accounts, di, Change { username: Some("di"), ..Default::default() }).await.unwrap();
        let (none, homes) = (std::collections::HashMap::new(), std::collections::HashMap::new());
        crate::handle_history::reconcile(&state.accounts, &none, &homes, &[], now()).await.unwrap();
        change(&state.accounts, ada.id, Change { username: Some("bob"), ..Default::default() }).await.unwrap();
        change(&state.accounts, di, Change { username: Some("anc"), ..Default::default() }).await.unwrap();
        remove_agent(&state.accounts, &state.db, state.workspace.id, aria).await.unwrap();
        assert_eq!(kept().await, all);
        // And the next start reads them as this one did: the agent's @ari ended a day ago.
        crate::handle_history::reconcile(&state.accounts, &none, &homes, &[], now()).await.unwrap();
        let history = crate::handle_history::all(&state.accounts).await.unwrap();
        let ari = history.iter().find(|h| h.user == aria && h.handle == "ari").and_then(|h| h.until);
        assert_eq!(ari, Some(until - 30 * day));
        drop(state);
        let _ = std::fs::remove_dir_all(&data);
    }
}
