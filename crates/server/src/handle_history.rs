//! Which party held which handle, from when until when (the installation's `handle_history`, in `accounts.db`). A
//! handle given up is free for anyone at once (see `mentions`), so a handle alone no longer names one party for good:
//! the commits made under one (its address at the server's host, `handle@host`, and the `Asked-by`/`Author` lines
//! naming it) are their holder's at the time they were made (see `contributions::Authors`), and the keys that verify
//! them are listed under it for that time (see `signing::allowed_signers`).
//!
//! A party's rows follow one another: each handle they took, from when they took it (made with it, or renamed to it)
//! until they gave it up (renamed away, or removed: an agent removed is kept as `<handle>~<id>`), the one they hold now
//! open-ended. Every change of a handle goes through `accounts` (`add_person`, `add_agent`, `change`,
//! `remove_agent`), which writes it here (`taken`, `changed`). What came before this table was seeded once by its
//! migration (accounts migration 12) as well as could be.

use std::collections::HashMap;

use polybius_protocol::{Id, Timestamp};

use crate::{db::Db, error::ApiResult};

/// A handle a party held, and when: from `since`, until `until` (none: they hold it now). In lowercase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub user: Id,
    pub handle: String,
    pub since: Timestamp,
    pub until: Option<Timestamp>,
}

/// Every handle held on the installation, oldest first.
pub async fn all(accounts: &Db) -> ApiResult<Vec<Held>> {
    let conn = accounts.conn().await;
    let mut rows = conn.query("SELECT user_id, handle, since, until FROM handle_history ORDER BY since, user_id", ()).await?;
    let mut all = Vec::new();
    while let Some(row) = rows.next().await? {
        all.push(Held { user: row.get(0)?, handle: row.get(1)?, since: row.get(2)?, until: row.get(3)? });
    }
    Ok(all)
}

/// `user` takes `handle` at `at`, as their account is made with it.
pub async fn taken(conn: &turso::Connection, user: Id, handle: &str, at: Timestamp) -> turso::Result<()> {
    let handle = handle.to_lowercase();
    conn.execute("INSERT INTO handle_history (user_id, handle, since) VALUES (?1, ?2, ?3)", (user, handle.as_str(), at))
        .await?;
    free_for_the_version_before(conn, &[&handle]).await
}

/// `user` gives up `old` for `new` at `at` (renamed, or removed). A party with no row yet (made before rows were kept
/// for everyone, a test's) is held to have had `old` since their account was made.
pub async fn changed(conn: &turso::Connection, user: Id, old: &str, new: &str, at: Timestamp) -> turso::Result<()> {
    let (old, new) = (old.to_lowercase(), new.to_lowercase());
    if old == new {
        return Ok(());
    }
    let mut rows = conn.query("SELECT 1 FROM handle_history WHERE user_id = ?1 LIMIT 1", [user]).await?;
    let known = rows.next().await?.is_some();
    drop(rows);
    if known {
        conn.execute("UPDATE handle_history SET until = ?2 WHERE user_id = ?1 AND until IS NULL", (user, at)).await?;
    } else {
        conn.execute(
            "INSERT INTO handle_history (user_id, handle, since, until)
             SELECT id, ?2, MIN(created_at, ?3), ?3 FROM users WHERE id = ?1",
            (user, old.as_str(), at),
        )
        .await?;
    }
    conn.execute("INSERT INTO handle_history (user_id, handle, since) VALUES (?1, ?2, ?3)", (user, new.as_str(), at)).await?;
    free_for_the_version_before(conn, &[&old, &new]).await
}

/// Keeps the handles renamed before (`retired_handles`, which nothing here reads: see accounts migration 11) true to
/// what this version does, for the version before brought back by a rollback with no backup to restore, which reads
/// them as still their party's: a handle given up or taken is no one's hold any more.
async fn free_for_the_version_before(conn: &turso::Connection, handles: &[&str]) -> turso::Result<()> {
    for handle in handles {
        conn.execute("DELETE FROM retired_handles WHERE handle = ?1", [*handle]).await?;
    }
    Ok(())
}

/// Who held each handle when, among some parties (a workspace's): to tell whose a handle was at a time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Holders(HashMap<String, Vec<Held>>);

impl Holders {
    /// The rows of `history` of the parties `parties` (each by their id and their handle now). A party with no row
    /// (made before rows were kept for everyone, a test's) is held to have always had their handle now.
    pub fn of(history: &[Held], parties: &[(Id, &str)]) -> Self {
        let mut by_handle: HashMap<String, Vec<Held>> = HashMap::new();
        for held in history.iter().filter(|h| parties.iter().any(|(id, _)| *id == h.user)) {
            by_handle.entry(held.handle.to_lowercase()).or_default().push(held.clone());
        }
        for (id, handle) in parties {
            if !history.iter().any(|h| h.user == *id) {
                let held = Held { user: *id, handle: handle.to_lowercase(), since: Timestamp::MIN, until: None };
                by_handle.entry(held.handle.clone()).or_default().push(held);
            }
        }
        for rows in by_handle.values_mut() {
            rows.sort_by_key(|h| (h.since, h.user));
        }
        Self(by_handle)
    }

    /// Whether anyone of them ever held `handle`.
    pub fn known(&self, handle: &str) -> bool {
        self.0.contains_key(&handle.to_lowercase())
    }

    /// Who held `handle` at `at`: the one who held it then; before anyone did, the first who held it (a commit older
    /// than the handle here, brought in from elsewhere, is its first holder's); when it was free, no one.
    pub fn holder(&self, handle: &str, at: Timestamp) -> Option<Id> {
        let rows = self.0.get(&handle.to_lowercase())?;
        if let Some(held) = rows.iter().rev().find(|h| h.since <= at && h.until.is_none_or(|until| at < until)) {
            return Some(held.user);
        }
        rows.first().filter(|first| at < first.since).map(|first| first.user)
    }

    /// The handles `user` held, oldest first, each with whether it is the first anyone held of it (none held it before).
    pub fn of_user(&self, user: Id) -> Vec<(&Held, bool)> {
        let mut found: Vec<(&Held, bool)> = self
            .0
            .values()
            .flat_map(|rows| rows.iter().enumerate().filter(|(_, h)| h.user == user).map(|(i, h)| (h, i == 0)))
            .collect();
        found.sort_by_key(|(h, _)| h.since);
        found
    }

    /// Every row, in a stable order (what the published copies are made from: see `mirror`).
    pub fn print(&self) -> Vec<String> {
        let mut lines: Vec<String> =
            self.0.values().flatten().map(|h| format!("{} {} {} {:?}", h.handle, h.user, h.since, h.until)).collect();
        lines.sort();
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(user: Id, handle: &str, since: Timestamp, until: Option<Timestamp>) -> Held {
        Held { user, handle: handle.into(), since, until }
    }

    #[test]
    fn a_handle_is_its_holder_s_at_the_time() {
        // Aria (1) was @aria from 100 to 200, then @ari; Bo (2) took @aria at 300; Cy (3) has no row.
        let history = [held(1, "aria", 100, Some(200)), held(1, "ari", 200, None), held(2, "aria", 300, None)];
        let holders = Holders::of(&history, &[(1, "ari"), (2, "aria"), (3, "cy")]);
        assert_eq!(holders.holder("aria", 150), Some(1));
        assert_eq!(holders.holder("ARIA", 199), Some(1));
        // Free between: no one's; then Bo's.
        assert_eq!(holders.holder("aria", 250), None);
        assert_eq!(holders.holder("aria", 300), Some(2));
        assert_eq!(holders.holder("ari", 250), Some(1));
        // Before anyone held it: its first holder's.
        assert_eq!(holders.holder("aria", 0), Some(1));
        assert_eq!(holders.holder("ari", 0), Some(1));
        // A party with no row has always had their handle; a handle no one held is no one's.
        assert_eq!(holders.holder("cy", 0), Some(3));
        assert_eq!(holders.holder("nobody", 0), None);
        assert!(holders.known("aria") && !holders.known("nobody"));
        let aria: Vec<(&str, bool)> = holders.of_user(1).into_iter().map(|(h, first)| (h.handle.as_str(), first)).collect();
        assert_eq!(aria, [("aria", true), ("ari", true)]);
        assert_eq!(holders.of_user(2).into_iter().map(|(_, first)| first).collect::<Vec<_>>(), [false]);
        // Only the parties given are known.
        assert_eq!(Holders::of(&history, &[(2, "aria")]).holder("aria", 150), Some(2));
    }
}
