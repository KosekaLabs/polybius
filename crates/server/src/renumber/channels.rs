//! The step of `db::MIGRATIONS` that gives channels identifiers in place of numbers (see `renumber`): each channel's is
//! the one its folder was already named by (`layout::channel_folder`), so no folder moves. As it is frozen with its
//! step, nothing outside it uses it.
//!
//! Besides the columns, the settings named by a channel's number are named by its identifier (`settings`): a mirror's,
//! what its publications and its signed commits keep, for whom an agent's copy of it works. What a setting holds is
//! read either way by the code that reads it (`Named`), so values stay as they are. No text names a channel by its
//! number: a link to one names it by its slug (`/?c=hq&file=Base.md`).

use polybius_protocol::{Id, Kind};

use super::{Column, column, column_where, rebuild, record};

const C: Kind = Kind::Channel;

/// Every column that names a channel by its number.
const COLUMNS: &[Column] = &[
    column("channels", "id", C),
    column("members", "channel_id", C),
    column("former_members", "channel_id", C),
    column("messages", "channel_id", C),
    column("messages", "via_asked_in", C),
    column("repositories", "channel_id", C),
    column("pull_requests", "channel_id", C),
    column("agent_sessions", "channel_id", C),
    column("agent_requests", "asked_in", C),
    column("agent_posts", "channel_id", C),
    column("agent_pending", "channel_id", C),
    column("agent_answered", "channel_id", C),
    column("drafts", "channel_id", C),
    column("reads", "channel_id", C),
    column("agent_branches", "channel_id", C),
    column("agent_branches", "place_channel", C),
    column("connected_time", "channel_id", C),
    column("agent_notices", "channel_id", C),
    column("memories", "source_channel", C),
    // (A memory's audience names its channel, or its member: a person, named by the identifier their number will
    // have, `Id::of_number`, so the column holds identifiers alone from now on.)
    column_where("memories", "audience_id", C, "audience = 'channel'"),
    column_where("memories", "audience_id", Kind::User, "audience = 'member'"),
    column("agent_grants", "channel_id", C),
    column("agent_usage", "channel_id", C),
    column("agent_under_way", "channel_id", C),
    column("agent_jobs", "channel_id", C),
    column("tasks", "channel_id", C),
    column("slug_moves", "channel_id", C),
];

/// The step's statements, once its Rust has made the tables again (their indexes made again with them).
pub(crate) const SQL: &str = "";

/// What the step makes in Rust, in its transaction (see the module's words).
pub(crate) fn prepare(conn: &turso::Connection) -> std::pin::Pin<Box<dyn Future<Output = turso::Result<()>> + Send + '_>> {
    Box::pin(async move {
        settings(conn).await?;
        // (The session kept through a restart names its places' channels by number: none is taken back across this
        // step, whose tools changed anyway, and its work goes on in a new session, as across `renumber::messages`.)
        conn.execute("DELETE FROM agent_kept_session", ()).await?;
        // (The channel a workspace began with, kept by number by an early step, read by nothing since.)
        conn.execute("DELETE FROM settings WHERE key = 'home_channel'", ()).await?;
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

/// The settings whose keys name a channel by its number, by the prefix before it: a mirror's settings, what its
/// publications keep, its last publication, its exemptions, its signed commits' twins, and for whom an agent's copy of
/// it works (`agent_copy_for:<channel>`, or `…@<channel>-<thread>` for a session's own).
const KEYED: &[&str] =
    &["mirror:", "mirror_published:", "mirror_last:", "mirror_exempt:", "signed_commits:", "agent_copy_for:"];

/// `key`, a setting's, naming its channel by its identifier where it named it by its number (see `KEYED`).
pub(crate) fn key_renamed(key: &str) -> Option<String> {
    let prefix = KEYED.iter().find(|p| key.starts_with(**p))?;
    let rest = &key[prefix.len()..];
    let named = |n: &str| n.parse::<i64>().ok().filter(|_| n.bytes().all(|b| b.is_ascii_digit())).map(|n| Id::of_number(C, n));
    let renamed = match rest.split_once('@') {
        None => named(rest)?.to_string(),
        Some((channel, place)) => {
            // (A session's own place was named by identifiers already, a step before (`messages::copies_noted`): only
            // the channel of its copy is still a number then.)
            let (place_channel, thread) = place.split_once('-')?;
            let place_channel = named(place_channel).or_else(|| Id::parse(place_channel))?;
            format!("{}@{place_channel}-{thread}", named(channel)?)
        }
    };
    Some(format!("{prefix}{renamed}"))
}

/// Each setting named by a channel's number, named by its identifier (see `KEYED`).
async fn settings(conn: &turso::Connection) -> turso::Result<()> {
    let mut renamed = Vec::new();
    let mut rows = conn.query("SELECT key FROM settings", ()).await?;
    while let Some(row) = rows.next().await? {
        let key = row.get::<String>(0)?;
        if let Some(new) = key_renamed(&key) {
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
    use super::*;

    fn c(n: i64) -> Id {
        Id::of_number(C, n)
    }

    #[test]
    fn settings_named_by_a_channels_number_are_named_by_its_identifier() {
        assert_eq!(key_renamed("mirror:4"), Some(format!("mirror:{}", c(4))));
        assert_eq!(key_renamed("signed_commits:12"), Some(format!("signed_commits:{}", c(12))));
        let thread = Id::of_number(Kind::Message, 9);
        assert_eq!(key_renamed(&format!("agent_copy_for:3@3-{thread}")), Some(format!("agent_copy_for:{0}@{0}-{thread}", c(3))));
        assert_eq!(key_renamed("agent_copy_for:3@3-0"), Some(format!("agent_copy_for:{0}@{0}-0", c(3))));
        // As the step before leaves it (its place named by identifiers already, its copy's channel by number).
        let place_named = format!("agent_copy_for:3@{}-{thread}", c(3));
        assert_eq!(key_renamed(&place_named), Some(format!("agent_copy_for:{0}@{0}-{thread}", c(3))));
        // (Named already, or no channel's: left.)
        for kept in [format!("mirror:{}", c(4)), "mirror_base".to_owned(), "channel_order".to_owned(), "mirror:x1".to_owned()] {
            assert_eq!(key_renamed(&kept), None, "{kept}");
        }
    }

    /// A memory's audience names its channel, or its person, by the identifier each has from now on; the workspace's
    /// and the agent's own name none.
    #[tokio::test]
    async fn a_memory_s_audience_is_named_by_an_identifier_of_its_kind() {
        let db = turso::Builder::new_local(":memory:").build().await.unwrap();
        let conn = db.connect().unwrap();
        conn.execute_batch(
            "CREATE TABLE memories (id INTEGER PRIMARY KEY AUTOINCREMENT, audience TEXT NOT NULL,
                 audience_id INTEGER NOT NULL DEFAULT 0, source_channel INTEGER);
             INSERT INTO memories (audience, audience_id, source_channel) VALUES ('channel', 4, 4), ('member', 4, NULL),
                    ('workspace', 0, 7), ('agent', 0, NULL);",
        )
        .await
        .unwrap();
        let columns: Vec<Column> = COLUMNS.iter().copied().filter(|c| c.table == "memories").collect();
        record(&conn, &columns).await.unwrap();
        rebuild(&conn, "memories", &columns).await.unwrap();
        let mut rows = conn.query("SELECT audience_id, source_channel FROM memories ORDER BY id", ()).await.unwrap();
        let mut found = Vec::new();
        while let Some(row) = rows.next().await.unwrap() {
            found.push((row.get::<String>(0).unwrap(), row.get::<Option<String>>(1).unwrap()));
        }
        let person = Id::of_number(Kind::User, 4).to_string();
        let expected = [
            (c(4).to_string(), Some(c(4).to_string())),
            (person, None),
            (String::new(), Some(c(7).to_string())),
            (String::new(), None),
        ];
        assert_eq!(found, expected);
        // (Made later, a memory's audience is empty unless given.)
        conn.execute("INSERT INTO memories (audience) VALUES ('workspace')", ()).await.unwrap();
        let mut rows = conn.query("SELECT audience_id FROM memories ORDER BY id DESC LIMIT 1", ()).await.unwrap();
        assert_eq!(rows.next().await.unwrap().unwrap().get::<String>(0).unwrap(), "");
    }
}
