//! The database: one Turso file (Turso is SQLite rewritten in Rust), opened at start-up and brought to the latest
//! schema. Every change to the schema is a new entry in `MIGRATIONS`, never an edit of an old one; the database's
//! `user_version` records how many have run.

use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use mabe::{Context, Result};
use tokio::sync::{Mutex, MutexGuard};

/// Reading a record's identifier from a row: kept as text (see `polybius_protocol::Id`).
pub trait RowIds {
    /// The identifier in column `column`.
    fn id(&self, column: usize) -> turso::Result<polybius_protocol::Id>;
    /// The identifier in column `column`, if there is one there (`NULL` or empty: none).
    fn id_if_any(&self, column: usize) -> turso::Result<Option<polybius_protocol::Id>>;
}

impl RowIds for turso::Row {
    fn id(&self, column: usize) -> turso::Result<polybius_protocol::Id> {
        self.id_if_any(column)?.ok_or_else(|| turso::Error::ConversionFailure(format!("no identifier in column {column}")))
    }

    fn id_if_any(&self, column: usize) -> turso::Result<Option<polybius_protocol::Id>> {
        match self.get::<Option<String>>(column)? {
            None => Ok(None),
            Some(text) if text.is_empty() => Ok(None),
            Some(text) => {
                text.parse().map(Some).map_err(|e: polybius_protocol::NotAnId| turso::Error::ConversionFailure(e.to_string()))
            }
        }
    }
}

/// An identifier where a key cannot hold `NULL` (a place's thread: none for the conversation outside threads): `''`
/// for none (`RowIds::id_if_any` reads it back as none).
pub fn key_of(id: Option<polybius_protocol::Id>) -> turso::Value {
    turso::Value::Text(id.map(|id| id.to_string()).unwrap_or_default())
}

/// One step of a database's schema (`MIGRATIONS`, `accounts::ACCOUNT_MIGRATIONS`), run in a transaction of its own.
#[derive(Clone, Copy, Debug)]
pub enum Step {
    /// Its statements.
    Sql(&'static str),
    /// What its statements need that SQL cannot make (identifiers drawn, JSON rewritten), made in Rust first, in the
    /// same transaction; then its statements.
    Prepared(Prepare, &'static str),
}

/// What a step makes in Rust before its statements run (see `Step::Prepared`), on the connection inside its transaction.
pub type Prepare = for<'a> fn(&'a turso::Connection) -> Pin<Box<dyn Future<Output = turso::Result<()>> + Send + 'a>>;

impl Step {
    /// Its statements.
    pub fn sql(&self) -> &'static str {
        match self {
            Step::Sql(sql) | Step::Prepared(_, sql) => sql,
        }
    }
}

/// The schema, one step per entry, applied in order.
pub const MIGRATIONS: &[Step] = &[
    // 1: accounts, sessions, invites, channels and their members, messages.
    Step::Sql("
    CREATE TABLE users (
        id INTEGER PRIMARY KEY,
        username TEXT NOT NULL UNIQUE,
        display_name TEXT NOT NULL,
        password_hash TEXT NOT NULL,
        is_admin INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL
    );
    CREATE TABLE sessions (
        token_hash TEXT PRIMARY KEY,
        user_id INTEGER NOT NULL REFERENCES users(id),
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL
    );
    CREATE TABLE invites (
        token_hash TEXT PRIMARY KEY,
        created_by INTEGER REFERENCES users(id),
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        used_by INTEGER REFERENCES users(id)
    );
    CREATE TABLE channels (
        id INTEGER PRIMARY KEY,
        kind TEXT NOT NULL,
        name TEXT NOT NULL,
        topic TEXT NOT NULL DEFAULT '',
        created_by INTEGER NOT NULL REFERENCES users(id),
        created_at INTEGER NOT NULL
    );
    CREATE TABLE members (
        channel_id INTEGER NOT NULL REFERENCES channels(id),
        user_id INTEGER NOT NULL REFERENCES users(id),
        joined_at INTEGER NOT NULL,
        PRIMARY KEY (channel_id, user_id)
    );
    CREATE TABLE messages (
        id INTEGER PRIMARY KEY,
        channel_id INTEGER NOT NULL REFERENCES channels(id),
        author_id INTEGER NOT NULL REFERENCES users(id),
        thread_root INTEGER REFERENCES messages(id),
        body TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        edited_at INTEGER
    );
    CREATE INDEX messages_by_channel ON messages(channel_id, thread_root, id);
    CREATE INDEX messages_by_thread ON messages(thread_root, id);
    CREATE INDEX members_by_user ON members(user_id);
    "),
    // 2: attachments (files, images, voice messages), uploaded before their message is posted.
    Step::Sql("
    CREATE TABLE attachments (
        id INTEGER PRIMARY KEY,
        message_id INTEGER REFERENCES messages(id),
        uploader_id INTEGER NOT NULL REFERENCES users(id),
        name TEXT NOT NULL,
        mime TEXT NOT NULL,
        size INTEGER NOT NULL,
        kind TEXT NOT NULL,
        duration_ms INTEGER,
        transcript TEXT,
        created_at INTEGER NOT NULL
    );
    CREATE INDEX attachments_by_message ON attachments(message_id);
    "),
    // 3: agents are members too, marked as such (they never sign in).
    Step::Sql("
    ALTER TABLE users ADD COLUMN is_agent INTEGER NOT NULL DEFAULT 0;
    "),
    // 4: messages and attachments never reuse the id of a deleted one (without AUTOINCREMENT, SQLite gives a new row
    // the highest id plus one, so deleting the latest message or attachment would hand its id to the next one).
    Step::Sql("
    CREATE TABLE messages_next (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        channel_id INTEGER NOT NULL REFERENCES channels(id),
        author_id INTEGER NOT NULL REFERENCES users(id),
        thread_root INTEGER REFERENCES messages(id),
        body TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        edited_at INTEGER
    );
    INSERT INTO messages_next (id, channel_id, author_id, thread_root, body, created_at, edited_at)
        SELECT id, channel_id, author_id, thread_root, body, created_at, edited_at FROM messages;
    DROP TABLE messages;
    ALTER TABLE messages_next RENAME TO messages;
    CREATE INDEX messages_by_channel ON messages(channel_id, thread_root, id);
    CREATE INDEX messages_by_thread ON messages(thread_root, id);
    CREATE TABLE attachments_next (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        message_id INTEGER REFERENCES messages(id),
        uploader_id INTEGER NOT NULL REFERENCES users(id),
        name TEXT NOT NULL,
        mime TEXT NOT NULL,
        size INTEGER NOT NULL,
        kind TEXT NOT NULL,
        duration_ms INTEGER,
        transcript TEXT,
        created_at INTEGER NOT NULL
    );
    INSERT INTO attachments_next (id, message_id, uploader_id, name, mime, size, kind, duration_ms, transcript, created_at)
        SELECT id, message_id, uploader_id, name, mime, size, kind, duration_ms, transcript, created_at FROM attachments;
    DROP TABLE attachments;
    ALTER TABLE attachments_next RENAME TO attachments;
    CREATE INDEX attachments_by_message ON attachments(message_id);
    "),
    // 5: channels become open to their members only, so everyone keeps the channels they could read until now (all of
    // them: membership only meant being in one's sidebar); profile pictures (the version of the one on disk), channel
    // icons, optional project folders, the space's own settings (its name, its font, its first channel), and the fonts
    // uploaded to it.
    Step::Sql("
    ALTER TABLE users ADD COLUMN avatar INTEGER;
    ALTER TABLE channels ADD COLUMN icon TEXT;
    ALTER TABLE channels ADD COLUMN has_folder INTEGER NOT NULL DEFAULT 0;
    CREATE TABLE settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    CREATE TABLE fonts (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        name TEXT NOT NULL,
        mime TEXT NOT NULL,
        size INTEGER NOT NULL,
        uploaded_by INTEGER NOT NULL REFERENCES users(id),
        created_at INTEGER NOT NULL
    );
    INSERT INTO settings (key, value)
        SELECT 'home_channel', CAST(id AS TEXT) FROM channels WHERE kind = 'channel' AND name = 'general' ORDER BY id LIMIT 1;
    INSERT OR IGNORE INTO members (channel_id, user_id, joined_at)
        SELECT c.id, u.id, c.created_at FROM channels c, users u WHERE c.kind = 'channel' AND u.is_agent = 0;
    "),
    // 6: the devices that receive notifications (Web Push), each with where to send and its keys.
    Step::Sql("
    CREATE TABLE push_subscriptions (
        endpoint TEXT PRIMARY KEY,
        user_id INTEGER NOT NULL REFERENCES users(id),
        p256dh TEXT NOT NULL,
        auth TEXT NOT NULL,
        created_at INTEGER NOT NULL
    );
    CREATE INDEX push_by_user ON push_subscriptions(user_id);
    "),
    // 7: repositories in channels (a hosted one has a name, unique in the space; a linked one, its address on GitHub),
    // the tokens that clone, pull and push with one's account, and the pushes said in the conversations.
    Step::Sql("
    CREATE TABLE repositories (
        channel_id INTEGER PRIMARY KEY REFERENCES channels(id),
        kind TEXT NOT NULL,
        name TEXT UNIQUE,
        remote TEXT,
        created_by INTEGER NOT NULL REFERENCES users(id),
        created_at INTEGER NOT NULL
    );
    CREATE TABLE git_tokens (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        user_id INTEGER NOT NULL REFERENCES users(id),
        name TEXT NOT NULL,
        token_hash TEXT NOT NULL UNIQUE,
        created_at INTEGER NOT NULL,
        last_used_at INTEGER
    );
    CREATE INDEX git_tokens_by_user ON git_tokens(user_id);
    ALTER TABLE messages ADD COLUMN push TEXT;
    "),
    // 8: pull requests (numbered in their channel, each with its card in the conversation, and where its branches stood
    // once it was merged or closed) and their reviews (each member's latest).
    Step::Sql("
    CREATE TABLE pull_requests (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        channel_id INTEGER NOT NULL REFERENCES channels(id),
        number INTEGER NOT NULL,
        message_id INTEGER NOT NULL,
        author_id INTEGER NOT NULL REFERENCES users(id),
        title TEXT NOT NULL,
        body TEXT NOT NULL DEFAULT '',
        source TEXT NOT NULL,
        target TEXT NOT NULL,
        state TEXT NOT NULL DEFAULT 'open',
        merged_by INTEGER,
        merge_commit TEXT,
        base TEXT,
        head TEXT,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE UNIQUE INDEX pulls_by_number ON pull_requests(channel_id, number);
    CREATE INDEX pulls_by_message ON pull_requests(message_id);
    CREATE TABLE reviews (
        pull_id INTEGER NOT NULL REFERENCES pull_requests(id),
        user_id INTEGER NOT NULL REFERENCES users(id),
        verdict TEXT NOT NULL,
        commit_id TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (pull_id, user_id)
    );
    "),
    // 9: comments on the lines of pull requests' changes: replies in their threads, each anchored to a line of a file
    // in the version it was written on, with the lines of the patch it quotes.
    Step::Sql("
    CREATE TABLE line_comments (
        message_id INTEGER PRIMARY KEY REFERENCES messages(id),
        pull_id INTEGER NOT NULL REFERENCES pull_requests(id),
        path TEXT NOT NULL,
        side TEXT NOT NULL,
        line INTEGER NOT NULL,
        commit_id TEXT NOT NULL,
        excerpt TEXT NOT NULL
    );
    CREATE INDEX line_comments_by_pull ON line_comments(pull_id);
    "),
    // 10: git tokens go: a repository is never cloned, pulled or pushed, only changed from Polybius.
    Step::Sql("
    DROP INDEX git_tokens_by_user;
    DROP TABLE git_tokens;
    "),
    // 11: the agent's Claude Code sessions, one per place where it is asked (a conversation, and the thread in it: 0
    // for none), each with the newest message it has read there.
    Step::Sql("
    CREATE TABLE agent_sessions (
        channel_id INTEGER NOT NULL REFERENCES channels(id),
        thread_root INTEGER NOT NULL DEFAULT 0,
        session_id TEXT NOT NULL,
        seen INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (channel_id, thread_root)
    );
    "),
    // 12: what the agent asks to be allowed to do as it works, each card of a request (its first card's id is the
    // request's), who may decide (`members` or `admins`), its state, and who decided.
    Step::Sql("
    CREATE TABLE agent_requests (
        message_id INTEGER PRIMARY KEY REFERENCES messages(id),
        request_id INTEGER NOT NULL,
        tool TEXT NOT NULL,
        action TEXT NOT NULL,
        summary TEXT NOT NULL,
        deciders TEXT NOT NULL,
        state TEXT NOT NULL DEFAULT 'pending',
        decided_by INTEGER REFERENCES users(id),
        created_at INTEGER NOT NULL,
        decided_at INTEGER
    );
    CREATE INDEX agent_requests_by_request ON agent_requests(request_id);
    "),
    // 13: when each of the agent's sessions last read its place, so a message edited since is read again. A session
    // kept before counts as read when it was last kept.
    Step::Sql("
    ALTER TABLE agent_sessions ADD COLUMN seen_at INTEGER NOT NULL DEFAULT 0;
    UPDATE agent_sessions SET seen_at = updated_at;
    "),
    // 14: strictly one admin. An agent is never the admin, and of several people marked so, the first stays the admin.
    Step::Sql("
    UPDATE users SET is_admin = 0 WHERE is_agent = 1;
    UPDATE users SET is_admin = 0 WHERE is_admin = 1
        AND id <> (SELECT MIN(id) FROM users WHERE is_admin = 1);
    CREATE UNIQUE INDEX one_admin ON users(is_admin) WHERE is_admin = 1;
    "),
    // 15: the agent's proposals for the workspace's instructions, decided by the admin alone: what kind each request
    // is (`permission`, or `instructions`), and for a proposal the file as it was when its card was made (none if there
    // was none) and the whole new version, as the card shows it.
    Step::Sql("
    ALTER TABLE agent_requests ADD COLUMN kind TEXT NOT NULL DEFAULT 'permission';
    CREATE TABLE instructions_proposals (
        request_id INTEGER PRIMARY KEY,
        base TEXT,
        content TEXT NOT NULL
    );
    "),
    // 16: what the agent posted on its own (with its workspace tools), each with where and for whom: who asked the
    // work it was doing. The record stays when the message is deleted.
    Step::Sql("
    CREATE TABLE agent_posts (
        message_id INTEGER PRIMARY KEY,
        channel_id INTEGER NOT NULL,
        asked_by INTEGER NOT NULL REFERENCES users(id),
        created_at INTEGER NOT NULL
    );
    "),
    // 17: when each person was last here (their last use of Polybius before they left).
    Step::Sql("
    ALTER TABLE users ADD COLUMN last_seen INTEGER;
    "),
    // 18: what is asked of the agent, kept from the moment it is accepted until its answer is posted, so a restart
    // loses none: the message, its place (the conversation, and the thread in it: 0 for none) and who asked.
    Step::Sql("
    CREATE TABLE agent_pending (
        message_id INTEGER PRIMARY KEY,
        channel_id INTEGER NOT NULL,
        thread_root INTEGER NOT NULL DEFAULT 0,
        asked_by INTEGER NOT NULL REFERENCES users(id),
        created_at INTEGER NOT NULL
    );
    "),
    // 19: what each party is writing in each place (the conversation, and the thread in it: 0 for none), with its
    // files' ids in order, so a draft survives a reload and a restart; and whether each person's drafts show live to
    // the others (on unless they turn it off).
    Step::Sql("
    CREATE TABLE drafts (
        user_id INTEGER NOT NULL REFERENCES users(id),
        channel_id INTEGER NOT NULL,
        thread_root INTEGER NOT NULL DEFAULT 0,
        body TEXT NOT NULL,
        attachments TEXT NOT NULL DEFAULT '',
        started_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (user_id, channel_id, thread_root)
    );
    ALTER TABLE users ADD COLUMN live_drafts INTEGER NOT NULL DEFAULT 1;
    "),
    // 20: whether each party may deploy Polybius (the admin always may; the others when the admin lets them).
    Step::Sql("
    ALTER TABLE users ADD COLUMN may_deploy INTEGER NOT NULL DEFAULT 0;
    "),
    // 21: how far each party has read in each place (the conversation, and the thread in it: 0 for none): the newest
    // message read there, and when. Message ids only grow (migration 4), so a mark moves forward by its id.
    Step::Sql("
    CREATE TABLE reads (
        user_id INTEGER NOT NULL REFERENCES users(id),
        channel_id INTEGER NOT NULL,
        thread_root INTEGER NOT NULL DEFAULT 0,
        message_id INTEGER NOT NULL,
        read_at INTEGER NOT NULL,
        PRIMARY KEY (user_id, channel_id, thread_root)
    );
    CREATE INDEX reads_by_channel ON reads(channel_id);
    "),
    // 22: the GitHub account each person linked, if any: its login and its number, which the address of their commits
    // carries (GitHub's own address for an account), so GitHub shows them as theirs.
    Step::Sql("
    ALTER TABLE users ADD COLUMN github_login TEXT;
    ALTER TABLE users ADD COLUMN github_id INTEGER;
    "),
    // 23: a channel's name stays as its slug, its fixed name, and the name people see becomes its own column, starting
    // as the slug.
    Step::Sql("
    ALTER TABLE channels ADD COLUMN display_name TEXT NOT NULL DEFAULT '';
    UPDATE channels SET display_name = name WHERE kind = 'channel';
    "),
    // 24: whether each member manages each channel they are in (its name, icon and topic, who is in it): the admin
    // always does; a member when the admin lets them.
    Step::Sql("
    ALTER TABLE members ADD COLUMN may_manage INTEGER NOT NULL DEFAULT 0;
    "),
    // 25: a channel's picture, uploaded by whoever manages it (the version of the one on disk), shown in place of its
    // icon.
    Step::Sql("
    ALTER TABLE channels ADD COLUMN picture INTEGER;
    "),
    // 26: the agent's work left on branches of their own, not on their channel's main branch: the branch, why (it
    // clashed, or was stopped), the files that clashed, and the place it was asked in (0: none). Each is forgotten once
    // its commits reach the main branch, or the branch is gone.
    Step::Sql("
    CREATE TABLE agent_branches (
        channel_id INTEGER NOT NULL,
        branch TEXT NOT NULL,
        why TEXT NOT NULL,
        files TEXT NOT NULL DEFAULT '',
        place_channel INTEGER NOT NULL DEFAULT 0,
        place_thread INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (channel_id, branch)
    );
    "),
    // 27: channels the admin archives (when, if they are), with who was in each when it was archived, and since when;
    // and a channel deleted never gives its id to the next one (its folders, and what devices keep by it, are named by
    // it), so the table is made again with AUTOINCREMENT, as messages were in migration 4.
    Step::Sql("
    CREATE TABLE channels_next (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        kind TEXT NOT NULL,
        name TEXT NOT NULL,
        topic TEXT NOT NULL DEFAULT '',
        created_by INTEGER NOT NULL REFERENCES users(id),
        created_at INTEGER NOT NULL,
        icon TEXT,
        has_folder INTEGER NOT NULL DEFAULT 0,
        display_name TEXT NOT NULL DEFAULT '',
        picture INTEGER,
        archived_at INTEGER
    );
    INSERT INTO channels_next (id, kind, name, topic, created_by, created_at, icon, has_folder, display_name, picture)
        SELECT id, kind, name, topic, created_by, created_at, icon, has_folder, display_name, picture FROM channels;
    DROP TABLE channels;
    ALTER TABLE channels_next RENAME TO channels;
    CREATE TABLE former_members (
        channel_id INTEGER NOT NULL,
        user_id INTEGER NOT NULL REFERENCES users(id),
        joined_at INTEGER NOT NULL,
        archived_at INTEGER NOT NULL,
        PRIMARY KEY (channel_id, user_id, archived_at)
    );
    "),
    // 28: a few words about each party, on their profile; and the time each spent in Polybius (a person with a page of
    // theirs open and visible, an agent with a turn running), in milliseconds per bucket: a minute (its start), folded
    // into its hour after 30 days, per conversation shown (0: none) and kind of device ('' for an agent).
    Step::Sql("
    ALTER TABLE users ADD COLUMN bio TEXT NOT NULL DEFAULT '';
    CREATE TABLE connected_time (
        user_id INTEGER NOT NULL,
        start INTEGER NOT NULL,
        channel_id INTEGER NOT NULL DEFAULT 0,
        device TEXT NOT NULL DEFAULT '',
        ms INTEGER NOT NULL,
        PRIMARY KEY (user_id, start, channel_id, device)
    );
    "),
    // 29: where each person stopped in each voice message (milliseconds from its start), so it starts there again for
    // them, on any device. A message played to its end, or started over, has no row: it starts from the beginning.
    Step::Sql("
    CREATE TABLE voice_positions (
        user_id INTEGER NOT NULL,
        attachment_id INTEGER NOT NULL,
        position_ms INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (user_id, attachment_id)
    );
    CREATE INDEX voice_positions_by_attachment ON voice_positions(attachment_id);
    "),
    // 30: each person's devices: the id each browser keeps (unique per person), the name and the kind (phone, laptop,
    // desktop) it was first seen with or its person gave it, how it shows Polybius (theme, mode, dark), when it was
    // first seen and when it was last used.
    Step::Sql("
    CREATE TABLE devices (
        id INTEGER PRIMARY KEY,
        user_id INTEGER NOT NULL REFERENCES users(id),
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
    "),
    // 31: roles and powers. Each party has a role in the workspace (`head`, `member` or `agent`), and each member of a
    // channel one in it (`lead` or `member`); the powers over the server (`admin`, `update`, `monitor` granted by an
    // admin, `monitor_passed` passed on by a head) are grants, each with who made it. The admin before becomes a head,
    // keeps admin, and leads every channel (joining those they had left); those who managed a channel lead it; who
    // could deploy may update. There may now be several admins. (`is_admin`, `may_deploy` and `may_manage` are no longer
    // read, kept for a build rolled back to; the watchers granted before, kept in a setting, become grants at the next
    // start: `access::settle`, which also gives a lead to each channel left without one.)
    Step::Sql("
    ALTER TABLE users ADD COLUMN role TEXT NOT NULL DEFAULT 'member';
    UPDATE users SET role = 'agent' WHERE is_agent = 1;
    UPDATE users SET role = 'head' WHERE is_admin = 1 AND is_agent = 0;
    ALTER TABLE members ADD COLUMN role TEXT NOT NULL DEFAULT 'member';
    UPDATE members SET role = 'lead' WHERE may_manage = 1 AND user_id IN (SELECT id FROM users WHERE is_agent = 0);
    INSERT OR IGNORE INTO members (channel_id, user_id, joined_at, role)
        SELECT c.id, u.id, c.created_at, 'lead' FROM channels c, users u
        WHERE c.kind = 'channel' AND c.archived_at IS NULL AND u.is_admin = 1 AND u.is_agent = 0;
    UPDATE members SET role = 'lead'
        WHERE user_id IN (SELECT id FROM users WHERE is_admin = 1 AND is_agent = 0)
        AND channel_id IN (SELECT id FROM channels WHERE kind = 'channel' AND archived_at IS NULL);
    CREATE TABLE grants (
        user_id INTEGER NOT NULL REFERENCES users(id),
        power TEXT NOT NULL,
        granted_by INTEGER,
        granted_at INTEGER NOT NULL,
        PRIMARY KEY (user_id, power)
    );
    INSERT INTO grants (user_id, power, granted_by, granted_at)
        SELECT id, 'admin', NULL, created_at FROM users WHERE is_admin = 1 AND is_agent = 0;
    INSERT INTO grants (user_id, power, granted_by, granted_at)
        SELECT id, 'update', (SELECT MIN(id) FROM users WHERE is_admin = 1 AND is_agent = 0), created_at
        FROM users WHERE may_deploy = 1 AND is_admin = 0;
    DROP INDEX one_admin;
    "),
    // 32: what Polybius keeps for its agents to look up (see `downloads` and `told`). Who fetched each file an agent
    // sent, by kind (`view`: shown in place, or opened in a tab; `download`: downloaded), with the first and latest
    // time and how many times; and the notices Polybius gave each agent on its own, newest kept (where, for whom, what
    // kind, its words).
    Step::Sql("
    CREATE TABLE file_fetches (
        attachment_id INTEGER NOT NULL,
        user_id INTEGER NOT NULL,
        kind TEXT NOT NULL,
        first_at INTEGER NOT NULL,
        last_at INTEGER NOT NULL,
        times INTEGER NOT NULL,
        PRIMARY KEY (attachment_id, user_id, kind)
    );
    CREATE TABLE agent_notices (
        id INTEGER PRIMARY KEY,
        agent_id INTEGER NOT NULL,
        asker_id INTEGER NOT NULL,
        channel_id INTEGER NOT NULL,
        thread_root INTEGER,
        kind TEXT NOT NULL,
        words TEXT NOT NULL,
        at INTEGER NOT NULL
    );
    CREATE INDEX agent_notices_by_agent ON agent_notices(agent_id, id);
    "),
    // 33: each message's edits, kept as git keeps a file's history (see `message_edits`): its text before its first edit
    // (`n` 0, `change` the text whole, `at` when it was posted, or last edited before edits were kept), then each edit
    // (`n` 1, 2…, `change` its delta from the version before, `at` when it was made).
    Step::Sql("
    CREATE TABLE message_edits (
        message_id INTEGER NOT NULL,
        n INTEGER NOT NULL,
        at INTEGER NOT NULL,
        change TEXT NOT NULL,
        PRIMARY KEY (message_id, n)
    );
    "),
    // 34: the agents' memory (see `memory`): each memory an agent keeps (an episode, a fact or a skill), with its key
    // (a fact's, a skill's slug), its text, its audience (`workspace`, `channel`, `member`, `agent`; the channel or the
    // member in `audience_id`, 0 for none), whom it is about, when it comes due (a commitment), where it was written,
    // for whom and by whom, whether it is pinned, its state (`active`, `proposed`, `forgotten`, with why), whether an
    // import brought it, and how many times its text was written; one active memory per agent, kind, audience and key.
    // Each earlier text of a memory, with who wrote it and when, who replaced it, when and why. The agents there are
    // keep their own memory file until a head moves them to Polybius's (`agent_memory_<id>`: `own`).
    Step::Sql("
    CREATE TABLE memories (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        agent_id INTEGER NOT NULL,
        kind TEXT NOT NULL,
        key TEXT,
        summary TEXT,
        text TEXT NOT NULL,
        audience TEXT NOT NULL,
        audience_id INTEGER NOT NULL DEFAULT 0,
        subject_id INTEGER,
        due_at INTEGER,
        source_channel INTEGER,
        source_thread INTEGER,
        source_message INTEGER,
        asked_by INTEGER,
        written_by INTEGER,
        pinned INTEGER NOT NULL DEFAULT 0,
        status TEXT NOT NULL,
        imported INTEGER NOT NULL DEFAULT 0,
        revision INTEGER NOT NULL DEFAULT 1,
        reason TEXT,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE INDEX memories_by_agent ON memories(agent_id, status, kind);
    CREATE UNIQUE INDEX memories_one_per_key ON memories(agent_id, kind, audience, audience_id, key) WHERE status = 'active';
    CREATE TABLE memory_revisions (
        memory_id INTEGER NOT NULL,
        revision INTEGER NOT NULL,
        text TEXT NOT NULL,
        summary TEXT,
        written_by INTEGER,
        written_at INTEGER NOT NULL,
        replaced_by INTEGER,
        replaced_at INTEGER NOT NULL,
        reason TEXT,
        PRIMARY KEY (memory_id, revision)
    );
    INSERT OR IGNORE INTO settings (key, value) SELECT 'agent_memory_' || CAST(id AS TEXT), 'own' FROM users WHERE is_agent = 1;
    "),
    // 35: several agents in a workspace. Each agent keeps its own session in each place (an agent's sessions, and the
    // requests kept for it, by its id: the workspace's one agent until now takes those kept before; 0, from a version
    // rolled back to, stands for the first agent), and a head may remove an agent made in the settings (when, kept so its
    // messages still show who wrote them).
    Step::Sql("
    CREATE TABLE agent_sessions_next (
        channel_id INTEGER NOT NULL,
        thread_root INTEGER NOT NULL DEFAULT 0,
        agent_id INTEGER NOT NULL DEFAULT 0,
        session_id TEXT NOT NULL,
        seen INTEGER NOT NULL,
        updated_at INTEGER NOT NULL,
        seen_at INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (channel_id, thread_root, agent_id)
    );
    INSERT INTO agent_sessions_next (channel_id, thread_root, agent_id, session_id, seen, updated_at, seen_at)
        SELECT channel_id, thread_root, COALESCE((SELECT MIN(id) FROM users WHERE is_agent = 1), 0), session_id, seen,
               updated_at, seen_at
        FROM agent_sessions;
    DROP TABLE agent_sessions;
    ALTER TABLE agent_sessions_next RENAME TO agent_sessions;
    CREATE TABLE agent_pending_next (
        message_id INTEGER NOT NULL,
        agent_id INTEGER NOT NULL DEFAULT 0,
        channel_id INTEGER NOT NULL,
        thread_root INTEGER NOT NULL DEFAULT 0,
        asked_by INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (message_id, agent_id)
    );
    INSERT INTO agent_pending_next (message_id, agent_id, channel_id, thread_root, asked_by, created_at)
        SELECT message_id, COALESCE((SELECT MIN(id) FROM users WHERE is_agent = 1), 0), channel_id, thread_root, asked_by,
               created_at
        FROM agent_pending;
    DROP TABLE agent_pending;
    ALTER TABLE agent_pending_next RENAME TO agent_pending;
    ALTER TABLE users ADD COLUMN removed_at INTEGER;
    "),
    // 36: requests wait until someone decides them (see `approvals`): for each request, the agent that made it, for
    // whom (who asked its work) and where (the conversation and thread it worked in, where it is told of a decision
    // that came after its call stopped waiting), a hash of what it asked (a tool's input), and for a terminal's read
    // approved, the snapshot it was given (its secret-looking values hidden). The requests from before take their
    // card's author, conversation and thread; those still waiting, but the proposals and held commits, were made by
    // the server before this one, whose start expired them, and expire as they would have (they hold no hash to grant).
    // Then the one-time grants of the requests approved once their call had stopped waiting: the agent, the place, the
    // tool and the hash, until the agent asks the same again there.
    Step::Sql("
    ALTER TABLE agent_requests ADD COLUMN agent_id INTEGER;
    ALTER TABLE agent_requests ADD COLUMN asked_by INTEGER;
    ALTER TABLE agent_requests ADD COLUMN asked_in INTEGER;
    ALTER TABLE agent_requests ADD COLUMN asked_thread INTEGER;
    ALTER TABLE agent_requests ADD COLUMN input_hash TEXT;
    ALTER TABLE agent_requests ADD COLUMN result TEXT;
    UPDATE agent_requests SET
        agent_id = (SELECT m.author_id FROM messages m WHERE m.id = agent_requests.message_id),
        asked_in = (SELECT m.channel_id FROM messages m WHERE m.id = agent_requests.message_id),
        asked_thread = (SELECT m.thread_root FROM messages m WHERE m.id = agent_requests.message_id);
    UPDATE messages SET body = body || '

Expired: nobody answered in time.'
        WHERE id IN (SELECT message_id FROM agent_requests WHERE state = 'pending' AND kind IN ('permission', 'terminal'));
    UPDATE agent_requests SET state = 'expired', decided_at = created_at
        WHERE state = 'pending' AND kind IN ('permission', 'terminal');
    CREATE INDEX agent_requests_by_agent ON agent_requests(agent_id, request_id);
    CREATE TABLE agent_grants (
        request_id INTEGER PRIMARY KEY,
        agent_id INTEGER NOT NULL,
        channel_id INTEGER NOT NULL,
        thread_root INTEGER,
        tool TEXT NOT NULL,
        input_hash TEXT NOT NULL,
        granted_at INTEGER NOT NULL,
        used_at INTEGER
    );
    CREATE INDEX agent_grants_by_use ON agent_grants(agent_id, channel_id, tool, input_hash);
    "),
    // 37: what the agents' requests to their models take (see `usage`): per agent, day (since 1970, UTC) and place
    // (a conversation, and the thread in it or 0), the requests and their tokens (read anew, read from the cache,
    // written to it, written out), and how many of them, and their tokens, were subagents'.
    Step::Sql("
    CREATE TABLE agent_usage (
        agent_id INTEGER NOT NULL,
        day INTEGER NOT NULL,
        channel_id INTEGER NOT NULL,
        thread_root INTEGER NOT NULL,
        requests INTEGER NOT NULL DEFAULT 0,
        input_tokens INTEGER NOT NULL DEFAULT 0,
        cache_read_tokens INTEGER NOT NULL DEFAULT 0,
        cache_write_tokens INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        subagent_requests INTEGER NOT NULL DEFAULT 0,
        subagent_tokens INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (agent_id, day, channel_id, thread_root)
    );
    "),
    // 38: the agents' work under way (see `under_way`), per agent and place (a conversation, and the thread in it or
    // 0): for whom, since when, and the subagents it runs (JSON), so whatever stops the server, the work picks up.
    Step::Sql("
    CREATE TABLE agent_under_way (
        agent_id INTEGER NOT NULL,
        channel_id INTEGER NOT NULL,
        thread_root INTEGER NOT NULL,
        asker_id INTEGER NOT NULL,
        since INTEGER NOT NULL,
        subagents TEXT NOT NULL DEFAULT '[]',
        PRIMARY KEY (agent_id, channel_id, thread_root)
    );
    "),
    // 39: the resident sessions keepers hold (see `work::session::kept`), per agent and place (a conversation, and the
    // thread in it or 0): what the server back from a restart takes them again with (JSON).
    Step::Sql("
    CREATE TABLE agent_kept_sessions (
        agent_id INTEGER NOT NULL,
        channel_id INTEGER NOT NULL,
        thread_root INTEGER NOT NULL,
        record TEXT NOT NULL,
        updated_at INTEGER NOT NULL,
        PRIMARY KEY (agent_id, channel_id, thread_root)
    );
    "),
    // 40: whether a voice message's length was measured from its sound on the server (see `voice::measure_all`): those
    // from before kept the length the recording browser counted, wrong at times.
    Step::Sql("
    ALTER TABLE attachments ADD COLUMN length_measured INTEGER NOT NULL DEFAULT 0;
    "),
    // 41: the device a message was sent from, as it was known then (JSON: its kind and its name; see `SentFrom`).
    Step::Sql("
    ALTER TABLE messages ADD COLUMN sent_from TEXT;
    "),
    // 42: the agents' jobs and watches (see `agent_jobs`): per agent, the place it reports to (a conversation, and the
    // thread in it or 0), whom it was set for, what it is (`job` or `watch`, and its spec, JSON), when it began and is to
    // end at the latest, and when and how it ended.
    Step::Sql("
    CREATE TABLE agent_jobs (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        agent_id INTEGER NOT NULL,
        channel_id INTEGER NOT NULL,
        thread_root INTEGER NOT NULL,
        asker_id INTEGER NOT NULL,
        kind TEXT NOT NULL,
        spec TEXT NOT NULL,
        started_at INTEGER NOT NULL,
        ends_at INTEGER NOT NULL,
        ended_at INTEGER,
        outcome TEXT
    );
    CREATE INDEX agent_jobs_by_agent ON agent_jobs(agent_id, ended_at);
    "),
    // 43: what nothing reads any more goes. The tables the installation's accounts took over (the sessions, the
    // invites, the devices and the notification subscriptions: see `accounts`), and the fonts once uploaded to a
    // workspace; of a party, the hash of a password nobody signs in with, and what roles and powers replaced in
    // migration 31 (`is_admin`, `may_deploy`, and a member's `may_manage`); of a channel, whether it has a folder (it
    // has one when it has a repository, which its row in `repositories` says); of a repository, its kind and its
    // address elsewhere: each is hosted here.
    Step::Sql("
    DROP TABLE sessions;
    DROP TABLE invites;
    DROP TABLE devices;
    DROP TABLE push_subscriptions;
    DROP TABLE fonts;
    ALTER TABLE users DROP COLUMN password_hash;
    ALTER TABLE users DROP COLUMN is_admin;
    ALTER TABLE users DROP COLUMN may_deploy;
    ALTER TABLE members DROP COLUMN may_manage;
    ALTER TABLE channels DROP COLUMN has_folder;
    ALTER TABLE repositories DROP COLUMN kind;
    ALTER TABLE repositories DROP COLUMN remote;
    "),
    // 44: what is unread is said by the read marks alone, the same in every place. Two settings said from when
    // messages counted where a person had no mark (`unread_since`, outside threads) and from when a thread's replies
    // counted at all (`unread_threads_since`): the first starts of the versions that began counting them. What the
    // later of the two still kept from being new becomes marks: for each person and each thread that is theirs (in a
    // direct conversation, one they began, one they have a mark in, or a reply that mentions them) with a reply not
    // their own doing from before that time, past their mark there, their mark moves to the thread's newest reply from
    // before it, read at that time. Then the two settings go. (Outside threads a mark already counted alone; the
    // agents never counted from those times.)
    Step::Sql("
    INSERT OR REPLACE INTO reads (user_id, channel_id, thread_root, message_id, read_at)
    SELECT mb.user_id, mb.channel_id, m.thread_root,
           (SELECT MAX(x.id) FROM messages x
             WHERE x.thread_root = m.thread_root
               AND x.created_at < MAX(mb.joined_at,
                     MAX(COALESCE((SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'unread_since'), 0),
                         COALESCE((SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'unread_threads_since'), 0)))),
           MAX(COALESCE((SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'unread_since'), 0),
               COALESCE((SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'unread_threads_since'), 0))
    FROM members mb
    JOIN users me ON me.id = mb.user_id AND me.is_agent = 0
    JOIN channels c ON c.id = mb.channel_id
    JOIN messages m ON m.channel_id = mb.channel_id AND m.thread_root IS NOT NULL
    JOIN messages root ON root.id = m.thread_root
    LEFT JOIN reads r ON r.user_id = mb.user_id AND r.channel_id = mb.channel_id AND r.thread_root = m.thread_root
    WHERE m.created_at >= mb.joined_at
      AND m.created_at < MAX(COALESCE((SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'unread_since'), 0),
                             COALESCE((SELECT CAST(value AS INTEGER) FROM settings WHERE key = 'unread_threads_since'), 0))
      AND m.id > COALESCE(r.message_id, 0)
      AND (json_extract(CASE WHEN json_valid(m.push) THEN m.push END, '$.by') IS 'polybius'
           OR COALESCE(json_extract(CASE WHEN json_valid(m.push) THEN m.push END, '$.made_by'), m.author_id) <> mb.user_id)
      AND (c.kind = 'direct' OR root.author_id = mb.user_id OR r.message_id IS NOT NULL
           OR instr(lower(m.body), '@' || lower(me.username)) > 0)
    GROUP BY mb.user_id, mb.channel_id, m.thread_root;
    DELETE FROM settings WHERE key IN ('unread_since', 'unread_threads_since');
    "),
    // SVG pictures are shown as pictures (their scripts never run, see `files::SANDBOX`): those sent as files to
    // download until now become pictures too.
    Step::Sql(
        "UPDATE attachments SET kind = 'image', mime = 'image/svg+xml' WHERE kind = 'file' AND lower(name) LIKE '%.svg';",
    ),
    // How each channel's repository is versioned: Phased Versioning unless chosen.
    Step::Sql("ALTER TABLE channels ADD COLUMN versioning TEXT NOT NULL DEFAULT 'phased';"),
    // An agent writing a message in its author's name, at their request (see `Via`): the agent, and the conversation
    // (and thread) where it was asked.
    Step::Sql("
    ALTER TABLE messages ADD COLUMN via_agent INTEGER;
    ALTER TABLE messages ADD COLUMN via_asked_in INTEGER;
    ALTER TABLE messages ADD COLUMN via_asked_thread INTEGER;
    "),
    // A channel with no icon of its own shows a hash: those given the speech bubble a new channel used to start with
    // go back to it.
    Step::Sql("UPDATE channels SET icon = NULL WHERE icon = 'linear/chat-round-dots';"),
    // A message's sending key (`SEND_KEY_HEADER`): sent again with the same key by the same author, it is not posted
    // twice.
    Step::Sql("
    ALTER TABLE messages ADD COLUMN send_key TEXT;
    CREATE UNIQUE INDEX messages_send_key ON messages(author_id, send_key) WHERE send_key IS NOT NULL;
    "),
    // The tasks (see `tickets`): what people asked to be done, in ranked lists, a channel's (`channel_id`) or the
    // workspace's (0). An open task has its rank in its list (1 first, no gap); one done or dropped has rank 0, and says
    // how it ended (`outcome`), by whom, when, and the word said on it (`note`). `started_at`: when an agent last took
    // it up (a review before it is closed is one begun since).
    Step::Sql("
    CREATE TABLE tasks (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        channel_id INTEGER NOT NULL,
        rank INTEGER NOT NULL,
        title TEXT NOT NULL,
        text TEXT NOT NULL DEFAULT '',
        asked_by INTEGER NOT NULL,
        added_by INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        message_id INTEGER,
        state TEXT NOT NULL DEFAULT 'open',
        agent_id INTEGER,
        started_at INTEGER,
        waiting_on TEXT NOT NULL DEFAULT '',
        updated_at INTEGER NOT NULL,
        outcome TEXT,
        closed_by INTEGER,
        closed_at INTEGER,
        note TEXT NOT NULL DEFAULT '',
        patched_at INTEGER,
        patched_by INTEGER,
        patch TEXT NOT NULL DEFAULT '',
        patch_final TEXT NOT NULL DEFAULT '',
        patch_agreed INTEGER
    );
    CREATE INDEX tasks_by_list ON tasks(channel_id, outcome, rank);
    "),
    // The suggestions in the message box are no model's any more: each person's are learned from their own words (see
    // `suggest`). The workspace's choice of a model goes (whether a head had them on, the provider and the model); each
    // person's own choice to have none stays. A person's messages are found by their author, as the suggestions learn
    // from them.
    Step::Sql("
    DELETE FROM settings WHERE key IN ('suggestions_on', 'suggestions_provider', 'suggestions_model');
    CREATE INDEX messages_by_author ON messages(author_id, id);
    "),
    // One session for each agent, whichever place it is asked in: its harness's id for it (`agent_session`), and what
    // the server keeps of it while a keeper holds it, for a restart (`agent_kept_session`). The places' read marks stay
    // in `agent_sessions` (its session id is the agent's now); the per-place records stay, for an older version rolled
    // back to.
    Step::Sql("
    CREATE TABLE agent_session (
        agent_id INTEGER PRIMARY KEY,
        session_id TEXT NOT NULL,
        started_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    );
    CREATE TABLE agent_kept_session (
        agent_id INTEGER PRIMARY KEY,
        record TEXT NOT NULL,
        updated_at INTEGER NOT NULL
    );
    "),
    // No permission modes any more: the cards of what agents no longer ask for (a command under a permission mode, a
    // read of a terminal) still waiting are retired, each saying so: nobody can decide them any more. (The settings of
    // the modes and of asker-scoped reading, `agent_approvals` and `agent_reads_own_channels`, are read by no code now
    // but stay this round: the live version's rollback puts the old program back on this data, without a backup, and
    // it reads them. A later migration deletes them. An agent's `permissions` in `agent_harness_<id>` stays until its
    // setting next changes, which drops it: an older version then runs that agent unrestricted, its default.)
    Step::Sql("
    UPDATE messages SET body = body || '

Retired: agents no longer ask for this, so nothing was done.'
        WHERE id IN (SELECT message_id FROM agent_requests WHERE kind IN ('permission', 'terminal') AND state = 'pending');
    UPDATE agent_requests SET state = 'outdated', decided_at = CAST(strftime('%s', 'now') AS INTEGER) * 1000
        WHERE kind IN ('permission', 'terminal') AND state = 'pending';
    "),
    // The requests an agent answered, kept a day (`agent_answered`, see `pending::answered_lately`), so a call may still
    // name one after a restart; the request each job or watch was set for (`agent_jobs.request_id`), and each notice no
    // session could take was for (`agent_notices.request_id`), so the turn its end begins follows that request up (see
    // `agent_tools::for_request`). None for what was set or kept before.
    Step::Sql("
    CREATE TABLE agent_answered (
        message_id INTEGER NOT NULL,
        agent_id INTEGER NOT NULL,
        channel_id INTEGER NOT NULL,
        thread_root INTEGER NOT NULL,
        asked_by INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        answered_at INTEGER NOT NULL,
        PRIMARY KEY (message_id, agent_id)
    );
    CREATE INDEX agent_answered_by_agent ON agent_answered(agent_id, answered_at);
    ALTER TABLE agent_jobs ADD COLUMN request_id INTEGER;
    ALTER TABLE agent_notices ADD COLUMN request_id INTEGER;
    "),
    // The channels' slugs under way to their new ones (see `slugs`): each channel a batch moves, its slug and its
    // repository's name before and after, why it moved and for whom, the steps done and what each moved, written in the
    // same transaction as its new slug and removed once every step is done, so a move a stop cut short is finished at
    // the next start. What each step stops at, read as the batch is written (`slug_marks`: the newest memory, each
    // repository's main branch's tip, the instructions' text), so that only what was written before the move follows
    // it, and how far a step that goes in parts has gone. In every workspace, the batches whose links its messages
    // follow, by the workspace they came from (`slug_links_done`): the newest message they stop at, how far they went,
    // how many messages followed each move (a comma between), and whether they are done, so that no part is ever taken
    // twice and what it did is never lost; the same for each workspace renamed (`workspace_links_done`, by its move in
    // the accounts' `workspace_moves`, see `workspace_moves`): the newest message and memory it stops at, how far its
    // messages and its memories went, how many followed, and its stage (0 the messages, 1 the memories, 2 done). The
    // edits Polybius makes as a message's or a memory's links follow, told
    // apart in their histories (`by_polybius`: a memory's text as it is now, and each earlier one), as Polybius's, and
    // a message's last one apart from its author's (`rewritten_at`), so that it is not read as edited since.
    Step::Sql("
    CREATE TABLE slug_moves (
        batch INTEGER NOT NULL,
        channel_id INTEGER NOT NULL,
        from_slug TEXT NOT NULL,
        to_slug TEXT NOT NULL,
        from_repository TEXT NOT NULL,
        to_repository TEXT NOT NULL,
        display_name TEXT NOT NULL,
        why TEXT NOT NULL,
        by_name TEXT NOT NULL,
        steps TEXT NOT NULL DEFAULT '',
        messages INTEGER NOT NULL DEFAULT 0,
        memories INTEGER NOT NULL DEFAULT 0,
        repositories INTEGER NOT NULL DEFAULT 0,
        created_at INTEGER NOT NULL,
        PRIMARY KEY (batch, channel_id)
    );
    CREATE TABLE slug_marks (
        batch INTEGER NOT NULL,
        unit TEXT NOT NULL,
        mark TEXT NOT NULL DEFAULT '',
        upto INTEGER NOT NULL DEFAULT 0,
        cursor INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (batch, unit)
    );
    CREATE TABLE slug_links_done (
        origin INTEGER NOT NULL,
        batch INTEGER NOT NULL,
        upto INTEGER NOT NULL DEFAULT 0,
        cursor INTEGER NOT NULL DEFAULT 0,
        messages TEXT NOT NULL DEFAULT '',
        done INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (origin, batch)
    );
    CREATE TABLE workspace_links_done (
        move_id INTEGER PRIMARY KEY,
        upto INTEGER NOT NULL DEFAULT 0,
        cursor INTEGER NOT NULL DEFAULT 0,
        memories_upto INTEGER NOT NULL DEFAULT 0,
        memories_cursor INTEGER NOT NULL DEFAULT 0,
        messages INTEGER NOT NULL DEFAULT 0,
        memories INTEGER NOT NULL DEFAULT 0,
        stage INTEGER NOT NULL DEFAULT 0
    );
    ALTER TABLE message_edits ADD COLUMN by_polybius INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE memories ADD COLUMN by_polybius INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE memory_revisions ADD COLUMN by_polybius INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE messages ADD COLUMN rewritten_at INTEGER;
    "),
    // 56: each task named by an identifier (see `ids`), never by a number, which reads as its rank: see `TASK_IDS`.
    Step::Prepared(task_ids, TASK_IDS),
    // 57: each message and each file named by an identifier, never by a number; messages kept in the order they were
    // posted by their moments, no two the same: see `renumber::messages`.
    Step::Prepared(crate::renumber::messages::prepare, crate::renumber::messages::SQL),
    // 58: each channel named by an identifier, the one its folder was named by already: see `renumber::channels`.
    Step::Prepared(crate::renumber::channels::prepare, crate::renumber::channels::SQL),
    // 59: each person and agent named by an identifier, as the accounts name them, and with them the records still
    // numbered (memories, jobs, notices, pull requests, the journals' batches and moves); memories kept in the order
    // they were written by their moments, no two the same: see `renumber::people`.
    Step::Prepared(crate::renumber::people::prepare, crate::renumber::people::SQL),
    // 60: each person's past searches, kept for them alone (see `search::history`): one row per words searched, letters'
    // case aside (`words`, as search reads them: lowercase), its moment the latest, its words as last written.
    Step::Sql("
    CREATE TABLE search_history (
        id TEXT PRIMARY KEY NOT NULL,
        user_id TEXT NOT NULL,
        query TEXT NOT NULL,
        words TEXT NOT NULL,
        searched_at INTEGER NOT NULL
    );
    CREATE UNIQUE INDEX search_history_words ON search_history (user_id, words);
    CREATE INDEX search_history_latest ON search_history (user_id, searched_at);
    "),
    // 61: which harness owns each agent's kept session (`agent_session.harness`, none for sessions kept before):
    // switching an agent to another harness starts a new session rather than trying to resume the old harness's.
    Step::Sql("
    ALTER TABLE agent_session ADD COLUMN harness TEXT;
    "),
    // 62: tasks are called tickets (see `tickets`): the table, its index and its old-numbers table renamed, every row
    // kept as it is.
    Step::Sql("
    DROP INDEX IF EXISTS tasks_by_list;
    ALTER TABLE tasks RENAME TO tickets;
    CREATE INDEX tickets_by_list ON tickets(channel_id, outcome, rank);
    ALTER TABLE task_numbers RENAME TO ticket_numbers;
    "),
    // 63: a replaced instructions proposal links to the newer card in the same conversation (`replaced_by`) and keeps
    // whether that newer proposal clashed with it (`replaced_by_clashed`), while the newer card keeps whether it
    // replaced a waiting proposal and whether the two clashed (`replaces_waiting`, `replaced_clashed`).
    Step::Sql("
    ALTER TABLE agent_requests ADD COLUMN replaced_by TEXT;
    ALTER TABLE agent_requests ADD COLUMN replaces_waiting INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE agent_requests ADD COLUMN replaced_clashed INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE agent_requests ADD COLUMN replaced_by_clashed INTEGER NOT NULL DEFAULT 0;
    "),
    // 64: each person's pinned and recently visited repository files across all channels (`user_files`).
    Step::Sql("
    CREATE TABLE pinned_files (
        user_id TEXT NOT NULL,
        channel_id TEXT NOT NULL,
        path TEXT NOT NULL,
        pinned_at INTEGER NOT NULL,
        PRIMARY KEY (user_id, channel_id, path)
    );
    CREATE INDEX pinned_files_by_user ON pinned_files(user_id, pinned_at DESC);
    CREATE TABLE recent_files (
        user_id TEXT NOT NULL,
        channel_id TEXT NOT NULL,
        path TEXT NOT NULL,
        opened_at INTEGER NOT NULL,
        PRIMARY KEY (user_id, channel_id, path)
    );
    CREATE INDEX recent_files_by_user ON recent_files(user_id, opened_at DESC);
    "),
    // 65: every card of a request sits in a direct conversation of the agent with one of its people (see `approvals`):
    // the channel a request is about, kept with it now that its cards are no longer posted there (`channel_id`: for a
    // proposal for a channel's instructions, the channel its card was in), where each was asked kept with it rather than
    // read from where its card was, as is the agent asking where the oldest cards kept none (their card's author), and
    // the answers picked so far on a card of questions not answered yet
    // (`request_picks`: per request, per question, the places of the answers picked, as a JSON array, and who picked
    // them last; every copy shows them). The cards still in a channel move into direct conversations at the next start
    // (see `approvals::relocate`), and a request that move settles, waiting on no one any more, is marked until its
    // agent is told (`untold`), so that a start cut short before telling it tells it at the next.
    Step::Sql("
    ALTER TABLE agent_requests ADD COLUMN channel_id TEXT;
    ALTER TABLE agent_requests ADD COLUMN untold INTEGER NOT NULL DEFAULT 0;
    UPDATE agent_requests SET channel_id = (
        SELECT m.channel_id FROM messages m JOIN channels c ON c.id = m.channel_id
        WHERE m.id = agent_requests.message_id AND c.kind = 'channel')
        WHERE kind = 'channel-instructions';
    UPDATE agent_requests SET asked_in = (SELECT m.channel_id FROM messages m WHERE m.id = agent_requests.message_id)
        WHERE asked_in IS NULL OR asked_in = '';
    UPDATE agent_requests SET agent_id = (SELECT m.author_id FROM messages m WHERE m.id = agent_requests.message_id)
        WHERE agent_id IS NULL OR agent_id = '';
    CREATE TABLE request_picks (
        request_id TEXT NOT NULL,
        question INTEGER NOT NULL,
        picked TEXT NOT NULL,
        picked_by TEXT NOT NULL,
        at INTEGER NOT NULL,
        PRIMARY KEY (request_id, question)
    );
    "),
    // 66: why a request settled as outdated no longer applies (`outdated_reason`, see `OutdatedReason`): its card words
    // it. Every request settled before says `changed` (its file or branch changed since), but the cards of kinds no
    // longer made (a command under a permission mode, a read of a terminal, a change of the agents' conduct), which
    // were retired.
    Step::Sql("
    ALTER TABLE agent_requests ADD COLUMN outdated_reason TEXT NOT NULL DEFAULT 'changed';
    UPDATE agent_requests SET outdated_reason = 'retired'
        WHERE state = 'outdated' AND kind IN ('permission', 'terminal', 'conduct');
    "),
];

/// The step of `MIGRATIONS` that names each task by an identifier: one drawn for each (`ids::random`) as the step begins,
/// in Rust (`task_ids`, kept by the task's old number in `task_numbers`), and the table made again keyed by it, the
/// number and its counter gone. The reviews the agents' kept sessions counted for a ticket (see `subagents::snapshot`)
/// name it by its identifier from then on too. `ticket_numbers` (formerly `task_numbers`) stays, for the numbers past
/// messages, logs and memories cite: the starts after it write in each list's log, once, which number each ticket's
/// identifier replaces (its `logged`, see `tickets::cite_old_numbers`), and the agents' `ticket` tool, given an old
/// number, says the ticket's identifier.
pub(crate) const TASK_IDS: &str = "
    CREATE TABLE tasks_next (
        id TEXT PRIMARY KEY NOT NULL,
        channel_id INTEGER NOT NULL,
        rank INTEGER NOT NULL,
        title TEXT NOT NULL,
        text TEXT NOT NULL DEFAULT '',
        asked_by INTEGER NOT NULL,
        added_by INTEGER NOT NULL,
        created_at INTEGER NOT NULL,
        message_id INTEGER,
        state TEXT NOT NULL DEFAULT 'open',
        agent_id INTEGER,
        started_at INTEGER,
        waiting_on TEXT NOT NULL DEFAULT '',
        updated_at INTEGER NOT NULL,
        outcome TEXT,
        closed_by INTEGER,
        closed_at INTEGER,
        note TEXT NOT NULL DEFAULT '',
        patched_at INTEGER,
        patched_by INTEGER,
        patch TEXT NOT NULL DEFAULT '',
        patch_final TEXT NOT NULL DEFAULT '',
        patch_agreed INTEGER
    );
    INSERT INTO tasks_next (id, channel_id, rank, title, text, asked_by, added_by, created_at, message_id, state, agent_id,
            started_at, waiting_on, updated_at, outcome, closed_by, closed_at, note, patched_at, patched_by, patch,
            patch_final, patch_agreed)
        SELECT task_numbers.id, channel_id, rank, title, text, asked_by, added_by, created_at, message_id, state, agent_id,
            started_at, waiting_on, updated_at, outcome, closed_by, closed_at, note, patched_at, patched_by, patch,
            patch_final, patch_agreed
        FROM tasks JOIN task_numbers ON task_numbers.number = tasks.id;
    DROP TABLE tasks;
    DELETE FROM sqlite_sequence WHERE name = 'tasks';
    ALTER TABLE tasks_next RENAME TO tasks;
    CREATE INDEX tasks_by_list ON tasks(channel_id, outcome, rank);
";

/// The database, shared by every request. Its one connection is behind a lock, so statements run one after another:
/// simple and safe (SQLite-style databases take one writer at a time), and ample for a team. A pool of readers can come
/// later if it ever shows.
#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<turso::Connection>>,
    /// Its schema's steps (a workspace's `MIGRATIONS`, or the installation's accounts' own: see `accounts`).
    migrations: &'static [Step],
}

/// What a migration's rehearsal found in a copy of a database (see `Db::rehearse`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rehearsed {
    /// Its version before (how many migrations it had had), and after.
    pub before: usize,
    pub after: usize,
    /// How many tables it has, and rows in all of them, every one read.
    pub tables: usize,
    pub rows: i64,
}

impl Db {
    /// Opens (or creates) the database file at `path` and runs the migrations it lacks.
    pub async fn open(path: &str) -> Result<Self> {
        Self::open_at(path, MIGRATIONS, MIGRATIONS.len()).await
    }

    /// Opens (or creates) the database file at `path` with a schema of its own, `migrations` (the installation's
    /// accounts: see `accounts`), and runs the steps it lacks.
    pub async fn open_with(path: &str, migrations: &'static [Step]) -> Result<Self> {
        Self::open_at(path, migrations, migrations.len()).await
    }

    /// Opens the database file at `path` with the schema of its first `steps` migrations (a test's older workspace).
    async fn open_at(path: &str, migrations: &'static [Step], steps: usize) -> Result<Self> {
        let db = turso::Builder::new_local(path).build().await.context(format!("Could not open the database {path}."))?;
        let conn = db.connect().context("Could not connect to the database.")?;
        conn.busy_timeout(Duration::from_secs(5)).context("Could not set the database's busy timeout.")?;
        let db = Self { conn: Arc::new(Mutex::new(conn)), migrations };
        db.migrate(steps).await?;
        Ok(db)
    }

    /// Opens the database file at `path` as it is, its migrations left alone: to read what a workspace not served (an
    /// archived one, one that failed to open) keeps, never to write.
    pub async fn open_as_is(path: &str) -> Result<Self> {
        let db = turso::Builder::new_local(path).build().await.context(format!("Could not open the database {path}."))?;
        let conn = db.connect().context("Could not connect to the database.")?;
        conn.busy_timeout(Duration::from_secs(5)).context("Could not set the database's busy timeout.")?;
        Ok(Self { conn: Arc::new(Mutex::new(conn)), migrations: &[] })
    }

    /// A workspace's database as it was before migration `version` (a test's older workspace).
    #[cfg(test)]
    pub async fn open_before(path: &str, version: usize) -> Result<Self> {
        Self::open_at(path, MIGRATIONS, version - 1).await
    }

    /// A database of `migrations` as it was before migration `version` (a test's older installation).
    #[cfg(test)]
    pub async fn open_with_before(path: &str, migrations: &'static [Step], version: usize) -> Result<Self> {
        Self::open_at(path, migrations, version - 1).await
    }

    /// Opens a *copy* of a database at `path`, runs the migrations of `migrations` it lacks, then reads every row of
    /// every table: the migration's rehearsal (see `migration_rehearsal`). Never given the live file: a migration that
    /// ran cannot be taken back. Data newer than these migrations (an update to an older version) fails too.
    pub async fn rehearse(path: &str, migrations: &'static [Step]) -> Result<Rehearsed> {
        let db = Self::open_at(path, migrations, 0).await?;
        let before = db.version().await?;
        if before > migrations.len() {
            mabe::bail!("The data is newer than this version: it is at version {before}, this version knows {}.", migrations.len());
        }
        db.migrate(migrations.len()).await?;
        let after = db.version().await?;
        if after != migrations.len() {
            mabe::bail!("It is at version {after} after its migrations, not {}.", migrations.len());
        }
        let conn = db.conn().await;
        let mut names = Vec::new();
        let mut rows = conn
            .query("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name", ())
            .await
            .context("Could not list its tables.")?;
        while let Some(row) = rows.next().await.context("Could not list its tables.")? {
            names.push(row.get::<String>(0).context("A table's name could not be read.")?);
        }
        drop(rows);
        let mut counted = 0_i64;
        for name in &names {
            let quoted = name.replace('"', "\"\"");
            // (Every row read, not only counted: a count reads the table's tree, never its rows.)
            let mut rows =
                conn.query(format!("SELECT * FROM \"{quoted}\""), ()).await.context(format!("Could not read the table {name}."))?;
            while rows.next().await.context(format!("Could not read the table {name}."))?.is_some() {
                counted += 1;
            }
        }
        Ok(Rehearsed { before, after, tables: names.len(), rows: counted })
    }

    /// How many migrations the database has had (its `user_version`).
    async fn version(&self) -> Result<usize> {
        let conn = self.conn().await;
        let mut rows = conn.query("PRAGMA user_version", ()).await.context("Could not read the schema version.")?;
        let done: i64 = match rows.next().await.context("Could not read the schema version.")? {
            Some(row) => row.get(0).context("The schema version is not a number.")?,
            None => 0,
        };
        Ok(usize::try_from(done).unwrap_or(0))
    }

    /// The connection, for one request's statements.
    pub async fn conn(&self) -> MutexGuard<'_, turso::Connection> {
        self.conn.lock().await
    }

    async fn migrate(&self, steps: usize) -> Result<()> {
        let done = self.version().await?;
        let conn = self.conn().await;
        for (index, step) in self.migrations.iter().enumerate().take(steps).skip(done) {
            let version = index + 1;
            let migrated = async {
                conn.execute("BEGIN", ()).await?;
                if let Step::Prepared(prepare, _) = step {
                    prepare(&conn).await?;
                }
                conn.execute_batch(format!("{} PRAGMA user_version = {version}; COMMIT;", step.sql())).await
            };
            if let Err(e) = migrated.await {
                let _ = conn.execute("ROLLBACK", ()).await;
                return Err(e).context(format!("The database migration {version} failed."));
            }
            tracing::info!("Database migrated to version {version}");
        }
        Ok(())
    }
}

/// What `TASK_IDS` needs that its SQL cannot make, in its transaction (see `draw_task_ids`).
fn task_ids(conn: &turso::Connection) -> Pin<Box<dyn Future<Output = turso::Result<()>> + Send + '_>> {
    Box::pin(draw_task_ids(conn))
}

/// An identifier for each task, kept by its number (`task_numbers`), and the reviews each agent's kept session counted
/// for a task (`subagents::snapshot`, in its record's `subagents`) naming the task by it.
async fn draw_task_ids(conn: &turso::Connection) -> turso::Result<()> {
    let mut numbers = Vec::new();
    let mut rows = conn.query("SELECT id FROM tasks", ()).await?;
    while let Some(row) = rows.next().await? {
        numbers.push(row.get::<i64>(0)?);
    }
    drop(rows);
    conn.execute(
        "CREATE TABLE task_numbers (number INTEGER PRIMARY KEY, id TEXT NOT NULL UNIQUE, logged INTEGER NOT NULL DEFAULT 0)",
        (),
    )
    .await?;
    let mut ids = std::collections::HashMap::new();
    let mut given = std::collections::HashSet::new();
    for number in numbers {
        let id = loop {
            let id = crate::ids::random();
            if given.insert(id.clone()) {
                break id;
            }
        };
        conn.execute("INSERT INTO task_numbers (number, id) VALUES (?1, ?2)", (number, id.as_str())).await?;
        ids.insert(number, id);
    }
    let mut kept = Vec::new();
    let mut rows = conn.query("SELECT agent_id, record FROM agent_kept_session", ()).await?;
    while let Some(row) = rows.next().await? {
        kept.push((row.get::<i64>(0)?, row.get::<String>(1)?));
    }
    drop(rows);
    for (agent, record) in kept {
        let Ok(mut record) = serde_json::from_str::<serde_json::Value>(&record) else { continue };
        let mut renamed = false;
        // (A record of another shape is left as it is: never a panic in a migration.)
        let finished = record.pointer_mut("/subagents/finished").and_then(|f| f.as_array_mut()).into_iter().flatten();
        for number in finished.filter_map(|f| f.get_mut("reviewed")).filter(|r| r.is_i64()) {
            // (A task no longer there keeps its review counted, for none.)
            let id = number.as_i64().and_then(|n| ids.get(&n).cloned()).unwrap_or_default();
            *number = serde_json::Value::String(id);
            renamed = true;
        }
        if renamed {
            conn.execute("UPDATE agent_kept_session SET record = ?2 WHERE agent_id = ?1", (agent, record.to_string())).await?;
        }
    }
    Ok(())
}

/// Now, in milliseconds since the Unix epoch.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// A time a tool is given, in UTC, as the tools show them (`2026-11-16 22:51`, seconds optional): in milliseconds.
pub fn parse_utc(given: &str) -> Option<i64> {
    let given = given.trim().trim_end_matches("UTC").trim();
    let (date, clock) = given.split_once([' ', 'T']).unwrap_or((given, "00:00"));
    let mut date = date.split('-').map(str::parse::<i64>);
    let (year, month, day) = (date.next()?.ok()?, date.next()?.ok()?, date.next()?.ok()?);
    let mut clock = clock.split(':').map(str::parse::<i64>);
    let (hour, minute) = (clock.next()?.ok()?, clock.next().unwrap_or(Ok(0)).ok()?);
    let second = clock.next().unwrap_or(Ok(0)).ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    // Days from 1970-01-01 to a civil date (Howard Hinnant's algorithm, as `db::utc` reads them back).
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 86_400) + hour * 3600 + minute * 60 + second) * 1000)
}

/// A moment as people read it, in UTC: `2026-11-13 03:00:00`.
pub fn utc(ms: i64) -> String {
    let seconds = ms.div_euclid(1000);
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}", rest / 3600, rest % 3600 / 60, rest % 60)
}

/// A setting of the space (`settings` table), if set.
pub async fn setting(db: &Db, key: &str) -> crate::error::ApiResult<Option<String>> {
    let conn = db.conn().await;
    let mut rows = conn.query("SELECT value FROM settings WHERE key = ?1", [key]).await?;
    Ok(match rows.next().await? {
        Some(row) => Some(row.get(0)?),
        None => None,
    })
}

/// Sets (or, with `None`, removes) a setting of the space.
pub async fn set_setting(db: &Db, key: &str, value: Option<&str>) -> crate::error::ApiResult<()> {
    let conn = db.conn().await;
    match value {
        Some(value) => conn.execute("INSERT OR REPLACE INTO settings (key, value) VALUES (?1, ?2)", (key, value)).await?,
        None => conn.execute("DELETE FROM settings WHERE key = ?1", [key]).await?,
    };
    Ok(())
}

/// Every column of the database `db` that may hold a record's number rather than its identifier (see the tests that
/// guard the schemas): a primary key or a column naming a record (`id`, `…_id`, `…_by`) declared `INTEGER`, as
/// `table.column`, and each table that still counts its rows (`AUTOINCREMENT`), as `table` alone.
#[cfg(test)]
pub(crate) async fn numbered_columns(db: &Db) -> Vec<String> {
    let conn = db.conn().await;
    let mut tables = Vec::new();
    let sql = "SELECT name, sql FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name";
    let mut rows = conn.query(sql, ()).await.unwrap();
    while let Some(row) = rows.next().await.unwrap() {
        tables.push((row.get::<String>(0).unwrap(), row.get::<String>(1).unwrap()));
    }
    drop(rows);
    let mut found = Vec::new();
    for (table, made) in tables {
        if made.to_uppercase().contains("AUTOINCREMENT") {
            found.push(table.clone());
        }
        let sql = format!("SELECT name, type, pk FROM pragma_table_info('{table}')");
        let mut rows = conn.query(&sql, ()).await.unwrap();
        while let Some(row) = rows.next().await.unwrap() {
            let (name, kind, pk) = (row.get::<String>(0).unwrap(), row.get::<String>(1).unwrap(), row.get::<i64>(2).unwrap());
            let names = name == "id" || name.ends_with("_id") || name.ends_with("_by");
            if kind.eq_ignore_ascii_case("INTEGER") && (names || pk > 0) {
                found.push(format!("{table}.{name}"));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{c, u};

    /// What a query counting rows answers.
    async fn count(db: &Db, sql: &str) -> i64 {
        let conn = db.conn().await;
        let mut rows = conn.query(sql, ()).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    /// No record of a workspace is named by a number once it is migrated: no key, and no column naming a record, is
    /// an integer, and no table counts its rows. What is listed holds no record's name: a day or a moment a row is of,
    /// a version or a place within its record (a memory's revision, a message's edit, a question on a card), someone else's number (GitHub's), or the old
    /// numbers kept to say which identifier replaced each.
    #[tokio::test]
    async fn no_record_of_a_workspace_is_named_by_a_number() {
        let folder = std::env::temp_dir().join(format!("polybius-numbered-columns-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let db = Db::open(&folder.join("workspace.db").to_string_lossy()).await.unwrap();
        let found = numbered_columns(&db).await;
        let named_by_no_record = [
            "agent_usage.day",
            "connected_time.start",
            "former_members.archived_at",
            "legacy_ids.number",
            "memory_revisions.revision",
            "message_edits.n",
            "request_picks.question",
            "ticket_numbers.number",
            "users.github_id",
        ];
        assert_eq!(found, named_by_no_record);
        drop(db);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn an_identifier_is_kept_as_text_and_read_back() {
        let db = turso::Builder::new_local(":memory:").build().await.unwrap();
        let conn = db.connect().unwrap();
        conn.execute("CREATE TABLE t (n INTEGER, id TEXT)", ()).await.unwrap();
        let id = crate::ids::new();
        conn.execute("INSERT INTO t VALUES (1, ?1), (2, NULL), (3, ''), (4, 'not one')", [id]).await.unwrap();
        let mut rows = conn.query("SELECT id FROM t ORDER BY n", ()).await.unwrap();
        let mut read = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            read.push((row.id_if_any(0).ok().flatten(), row.id(0).is_ok()));
        }
        assert_eq!(read, [(Some(id), true), (None, false), (None, false), (None, false)]);
        let mut rows = conn.query("SELECT id FROM t WHERE n = 4", ()).await.unwrap();
        assert!(rows.next().await.unwrap().unwrap().id_if_any(0).is_err(), "what is not one is refused");
    }

    #[tokio::test]
    async fn what_nothing_reads_goes_and_the_rest_stays() {
        let folder = std::env::temp_dir().join(format!("polybius-unused-schema-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("workspace.db").to_string_lossy().into_owned();
        // A workspace from before migration 43: its people, a channel with its members and its repository, and a row
        // in two of the tables that go.
        let older = Db::open_before(&path, 43).await.unwrap();
        older
            .conn()
            .await
            .execute_batch(
                "INSERT INTO users (username, display_name, password_hash, is_admin, may_deploy, role, created_at)
                 VALUES ('ada', 'Ada', '!', 1, 0, 'head', 1), ('bo', 'Bo', '!', 0, 1, 'member', 2);
                 INSERT INTO channels (kind, name, display_name, has_folder, created_by, created_at)
                 VALUES ('channel', 'plans', 'Plans', 1, 1, 3);
                 INSERT INTO members (channel_id, user_id, joined_at, may_manage, role)
                 VALUES (1, 1, 3, 1, 'lead'), (1, 2, 4, 0, 'member');
                 INSERT INTO repositories (channel_id, kind, name, remote, created_by, created_at)
                 VALUES (1, 'hosted', 'plans', NULL, 1, 3);
                 INSERT INTO fonts (name, mime, size, uploaded_by, created_at) VALUES ('one', 'font/woff2', 1, 1, 0);
                 INSERT INTO sessions (token_hash, user_id, created_at, expires_at) VALUES ('hash', 1, 0, 0);",
            )
            .await
            .unwrap();
        drop(older);
        let db = Db::open(&path).await.unwrap();
        // The people, the channel, who is in it and its repository are as they were.
        let people = crate::auth::all_users(&db).await.unwrap();
        let roles: Vec<_> = people.iter().map(|u| (u.username.as_str(), u.role)).collect();
        assert_eq!(roles, [("ada", polybius_protocol::Role::Head), ("bo", polybius_protocol::Role::Member)]);
        let channel = crate::chat::channel_by_id(&db, c(1)).await.unwrap().unwrap();
        assert_eq!((channel.display_name.as_str(), channel.members.as_slice()), ("Plans", &[u(1), u(2)][..]));
        assert_eq!(channel.leads, [u(1)]);
        assert_eq!(channel.repository.map(|r| r.name).as_deref(), Some("plans"));
        assert_eq!((channel.created_by, channel.archived_at), (u(1), None));
        let made = format!("SELECT COUNT(*) FROM repositories WHERE created_by = '{}' AND created_at = 3", u(1));
        assert_eq!(count(&db, &made).await, 1);
        // What went is no longer there, and a repository's name is still its own alone.
        let gone = [
            "SELECT password_hash FROM users",
            "SELECT is_admin FROM users",
            "SELECT may_deploy FROM users",
            "SELECT may_manage FROM members",
            "SELECT has_folder FROM channels",
            "SELECT kind FROM repositories",
            "SELECT remote FROM repositories",
            "SELECT COUNT(*) FROM sessions",
            "SELECT COUNT(*) FROM invites",
            "SELECT COUNT(*) FROM devices",
            "SELECT COUNT(*) FROM push_subscriptions",
            "SELECT COUNT(*) FROM fonts",
        ];
        let conn = db.conn().await;
        for sql in gone {
            assert!(conn.query(sql, ()).await.is_err(), "{sql}");
        }
        let twice = "INSERT INTO repositories (channel_id, name, created_by, created_at) VALUES (?1, 'plans', ?2, 4)";
        assert!(conn.execute(twice, (c(2), u(1))).await.is_err());
        drop(conn);
        drop(db);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn every_task_is_named_by_an_identifier_and_no_number_is_left() {
        let folder = std::env::temp_dir().join(format!("polybius-task-ids-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("workspace.db").to_string_lossy().into_owned();
        // A workspace from before the tasks had identifiers: three tasks (one done), numbered as they were, an agent's
        // session kept through a restart, whose review counted for the second, and a record of another shape.
        let version = MIGRATIONS.iter().position(|step| step.sql() == TASK_IDS).unwrap() + 1;
        let older = Db::open_before(&path, version).await.unwrap();
        older
            .conn()
            .await
            .execute_batch(
                r#"INSERT INTO tasks (id, channel_id, rank, title, asked_by, added_by, created_at, updated_at)
                 VALUES (1, 0, 1, 'A team lunch', 1, 1, 10, 10), (2, 3, 1, 'The search', 2, 4, 20, 20);
                 INSERT INTO tasks (id, channel_id, rank, title, asked_by, added_by, created_at, updated_at, outcome, closed_at)
                 VALUES (5, 3, 0, 'The header', 2, 4, 30, 40, 'done', 40);
                 INSERT INTO agent_kept_session (agent_id, record, updated_at) VALUES (4, '{"subagents": {"finished": [
                     {"id": "r1", "began": 15, "description": "review the search", "reviewed": 2},
                     {"id": "r2", "began": 16, "description": "look around", "reviewed": null}], "uses": []}}', 0),
                     (5, '[1, 2]', 0);"#,
            )
            .await
            .unwrap();
        drop(older);
        // Its rehearsal, on a copy, runs the step's Rust as a start does. (The copy has the file's log too: what was
        // written last may be in it alone.)
        let copy = folder.join("copy.db");
        std::fs::copy(&path, &copy).unwrap();
        let log = format!("{path}-wal");
        if std::path::Path::new(&log).exists() {
            std::fs::copy(&log, folder.join("copy.db-wal")).unwrap();
        }
        let rehearsed = Db::rehearse(&copy.to_string_lossy(), MIGRATIONS).await.unwrap();
        assert_eq!((rehearsed.before, rehearsed.after), (version - 1, MIGRATIONS.len()));
        // (Read as the step left it: the sessions kept through a restart go at a later one, `renumber::messages`.)
        let db = Db::open_before(&path, version + 1).await.unwrap();
        let named = async |db: &Db| {
            let conn = db.conn().await;
            let mut rows = conn.query("SELECT id, title FROM tasks ORDER BY created_at", ()).await.unwrap();
            let mut named = Vec::new();
            while let Some(row) = rows.next().await.unwrap() {
                named.push((row.get::<String>(0).unwrap(), row.get::<String>(1).unwrap()));
            }
            named
        };
        // Each task has an identifier of its own, the rest of it as it was.
        let tasks = named(&db).await;
        let titles: Vec<&str> = tasks.iter().map(|(_, title)| title.as_str()).collect();
        assert_eq!(titles, ["A team lunch", "The search", "The header"]);
        assert!(tasks.iter().all(|(id, _)| crate::ids::is_id(id)), "{tasks:?}");
        assert!(tasks[0].0 != tasks[1].0 && tasks[1].0 != tasks[2].0 && tasks[0].0 != tasks[2].0);
        // (Its channel still by its number: channels are named by identifiers at a later step, `renumber::channels`.)
        let conn = db.conn().await;
        let mut rows = conn.query("SELECT title, channel_id, closed_at FROM tasks WHERE id = ?1", [tasks[2].0.as_str()]).await.unwrap();
        let row = rows.next().await.unwrap().unwrap();
        let header: (String, i64, Option<i64>) = (row.get(0).unwrap(), row.get(1).unwrap(), row.get(2).unwrap());
        drop((row, rows, conn));
        assert_eq!(header, ("The header".to_owned(), 3, Some(40)));
        // No number is left, nor its counter, nor what the step made on its way.
        assert_eq!(count(&db, "SELECT COUNT(*) FROM tasks WHERE typeof(id) <> 'text'").await, 0);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM sqlite_sequence WHERE name = 'tasks'").await, 0);
        let conn = db.conn().await;
        assert!(conn.query("SELECT COUNT(*) FROM tasks_next", ()).await.is_err());
        // Each old number is kept with the identifier that replaces it, still to be written in the logs.
        let mut rows = conn.query("SELECT number, id, logged FROM task_numbers ORDER BY number", ()).await.unwrap();
        let mut numbers = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            numbers.push((row.get::<i64>(0).unwrap(), row.get::<String>(1).unwrap(), row.get::<i64>(2).unwrap()));
        }
        drop(rows);
        let kept = [(1, tasks[0].0.clone(), 0), (2, tasks[1].0.clone(), 0), (5, tasks[2].0.clone(), 0)];
        assert_eq!(numbers, kept);
        let mut rows = conn.query("SELECT record FROM agent_kept_session WHERE agent_id = 4", ()).await.unwrap();
        let record: String = rows.next().await.unwrap().unwrap().get(0).unwrap();
        drop(rows);
        drop(conn);
        // The review counted for the search names it by its identifier; the one counted for none, none.
        let record: serde_json::Value = serde_json::from_str(&record).unwrap();
        assert_eq!(record["subagents"]["finished"][0]["reviewed"], tasks[1].0.as_str());
        assert!(record["subagents"]["finished"][1]["reviewed"].is_null());
        assert_eq!(count(&db, "SELECT COUNT(*) FROM agent_kept_session WHERE agent_id = 5 AND record = '[1, 2]'").await, 1);
        // Opened again, through every step, every ticket keeps its identifier under the renamed tables.
        drop(db);
        let db = Db::open(&path).await.unwrap();
        let conn = db.conn().await;
        let mut rows = conn.query("SELECT id, title FROM tickets ORDER BY created_at", ()).await.unwrap();
        let mut tickets = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            tickets.push((row.get::<String>(0).unwrap(), row.get::<String>(1).unwrap()));
        }
        drop(rows);
        assert_eq!(tickets, tasks);
        let mut rows = conn.query("SELECT number, id, logged FROM ticket_numbers ORDER BY number", ()).await.unwrap();
        let mut kept_after = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            kept_after.push((row.get::<i64>(0).unwrap(), row.get::<String>(1).unwrap(), row.get::<i64>(2).unwrap()));
        }
        drop(rows);
        assert_eq!(kept_after, kept);
        assert!(conn.query("SELECT COUNT(*) FROM tasks", ()).await.is_err());
        assert!(conn.query("SELECT COUNT(*) FROM task_numbers", ()).await.is_err());
        drop(conn);
        assert_eq!(count(&db, "SELECT COUNT(*) FROM agent_kept_session").await, 0);
        drop(db);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[tokio::test]
    async fn a_request_keeps_where_it_was_asked_its_agent_and_its_channel() {
        let folder = std::env::temp_dir().join(format!("polybius-requests-kept-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("workspace.db").to_string_lossy().into_owned();
        // A workspace from before migration 65: the oldest kind of card, in #engine, keeping neither its agent nor
        // where it was asked, proposing a change of #engine's instructions.
        let version = MIGRATIONS.iter().position(|step| step.sql().contains("CREATE TABLE request_picks")).unwrap() + 1;
        let older = Db::open_before(&path, version).await.unwrap();
        older
            .conn()
            .await
            .execute_batch(&format!(
                "INSERT INTO users (id, username, display_name, role, is_agent, created_at)
                 VALUES ('{bo}', 'bo', 'Bo', 'member', 0, 1), ('{k}', 'claude', 'Claude', 'agent', 1, 2);
                 INSERT INTO channels (id, kind, name, created_by, created_at) VALUES ('{c1}', 'channel', 'engine', '{bo}', 0);
                 INSERT INTO messages (id, channel_id, author_id, body, created_at) VALUES ('{card}', '{c1}', '{k}', 'May I?', 5);
                 INSERT INTO agent_requests (message_id, request_id, kind, tool, action, summary, deciders, state, created_at,
                                             agent_id, asked_by, asked_in)
                 VALUES ('{card}', '{card}', 'channel-instructions', 'AGENTS.md', 'Change', '', 'leads', 'pending', 5,
                         NULL, '{bo}', NULL);",
                bo = u(1),
                k = u(2),
                c1 = c(1),
                card = crate::ids::m(1),
            ))
            .await
            .unwrap();
        drop(older);
        let db = Db::open(&path).await.unwrap();
        let conn = db.conn().await;
        let mut rows = conn.query("SELECT agent_id, asked_in, channel_id FROM agent_requests", ()).await.unwrap();
        let row = rows.next().await.unwrap().unwrap();
        let kept: (String, String, String) = (row.get(0).unwrap(), row.get(1).unwrap(), row.get(2).unwrap());
        assert_eq!(kept, (u(2).to_string(), c(1).to_string(), c(1).to_string()));
        drop(rows);
        drop(conn);
        drop(db);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
