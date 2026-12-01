//! Which party held which handle, from when until when (the installation's `handle_history`, in `accounts.db`). A
//! handle given up is free for anyone at once (see `mentions`), so a handle alone no longer names one party for good:
//! the commits made under one (its address at the server's host, `handle@host`, and the `Asked-by`/`Author` lines
//! naming it) are their holder's at the time they were made (see `contributions::Authors`, `work::authorship`), and
//! the keys that verify them are listed under it for that time (see `signing::allowed_signers`).
//!
//! A party's rows follow one another: each handle they took, from when they took it (made with it, or renamed to it)
//! until they gave it up (renamed away, or removed: an agent removed is kept as `<handle>~<id>`), the one they hold now
//! open-ended. Every change of a handle goes through `accounts` (`add_person`, `add_agent`, `change`,
//! `remove_agent`), which writes it here (`taken`, `changed`). What this version did not write itself (the handles of
//! before this table, and whatever a version before did on this data, brought back by a rollback) is brought in at
//! every start (`settle`), as exactly as what is known allows.

use std::collections::{HashMap, HashSet};

use polybius_protocol::{Id, Timestamp};

use crate::{db::Db, error::ApiResult};

/// A handle a party held, and when: from `since`, until `until` (none: they hold it now). In lowercase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub user: Id,
    pub handle: String,
    pub since: Timestamp,
    pub until: Option<Timestamp>,
    /// Whether it is the handle the party's account was made with: their first row, held since their account was made.
    pub at_creation: bool,
}

/// Every handle held on the installation, oldest first.
pub async fn all(accounts: &Db) -> ApiResult<Vec<Held>> {
    let conn = accounts.conn().await;
    let mut rows = conn
        .query(
            "SELECT h.user_id, h.handle, h.since, h.until, COALESCE(h.since = u.created_at AND NOT EXISTS
                 (SELECT 1 FROM handle_history e WHERE e.user_id = h.user_id AND e.since < h.since), 0)
             FROM handle_history h LEFT JOIN users u ON u.id = h.user_id ORDER BY h.since, h.user_id",
            (),
        )
        .await?;
    let mut all = Vec::new();
    while let Some(row) = rows.next().await? {
        all.push(Held {
            user: row.get(0)?,
            handle: row.get(1)?,
            since: row.get(2)?,
            until: row.get(3)?,
            at_creation: row.get::<i64>(4)? != 0,
        });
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

/// Keeps the handles renamed before (`retired_handles`, see accounts migration 7) true to what this version does, for
/// the version before brought back by a rollback with no backup to restore, which reads them as still their party's: a
/// handle given up or taken is no one's hold any more. (What they say of when a party was renamed is read at every
/// start, by `settle`, before anything here changes a handle.)
async fn free_for_the_version_before(conn: &turso::Connection, handles: &[&str]) -> turso::Result<()> {
    for handle in handles {
        conn.execute("DELETE FROM retired_handles WHERE handle = ?1", [*handle]).await?;
    }
    Ok(())
}

/// How long the version before held a handle given up for its party (accounts migration 7): its row of a rename says
/// `until` this long after it.
const KEPT_BEFORE: Timestamp = 30 * 24 * 60 * 60 * 1000;

/// Brings the rows up to date with the accounts (see `reconcile`), at every start, before anything changes a handle:
/// with the removals each workspace served knows (`users.removed_at`). What fails is said in the log and changes
/// nothing; the next start tries again.
pub async fn settle(install: &crate::workspaces::Installation) {
    let mut removed: HashMap<Id, Timestamp> = HashMap::new();
    for state in install.all() {
        match removals(&state.db).await {
            Ok(found) => {
                for (agent, at) in found {
                    removed.entry(agent).and_modify(|first| *first = (*first).min(at)).or_insert(at);
                }
            }
            Err(e) => {
                // (Without its removals, an agent removed there would be held removed now, for good.)
                tracing::warn!("Which handles were held when was not brought up to date (the next start tries again): {e}");
                return;
            }
        }
    }
    match reconcile(&install.accounts, &removed, crate::db::now()).await {
        Ok(0) => {}
        Ok(parties) => tracing::info!("Which handles were held when was brought up to date for {parties} parties"),
        Err(e) => tracing::warn!("Which handles were held when was not brought up to date (the next start tries again): {e}"),
    }
}

/// The agents removed from a workspace (its database), and when.
async fn removals(workspace: &Db) -> turso::Result<Vec<(Id, Timestamp)>> {
    let conn = workspace.conn().await;
    let mut rows = conn.query("SELECT id, removed_at FROM users WHERE removed_at IS NOT NULL", ()).await?;
    let mut found = Vec::new();
    while let Some(row) = rows.next().await? {
        found.push((row.get(0)?, row.get(1)?));
    }
    Ok(found)
}

/// Brings the rows up to date with the accounts as they are at `now`, the agents removed being `removed` (when each
/// was): whatever this version did not write itself. That is the handles of before this table, and whatever a version
/// before did on this data, brought back by a rollback (it writes no row, and a new account, a rename or a removal it
/// made shows only in the accounts). A party whose open row is their handle now, with nothing of theirs left unread,
/// stays as is; for the others, from their open row (or from their account's making, with no row):
///
/// - each rename a version before recorded (`retired_handles`, given up `KEPT_BEFORE` before its `until`), after their
///   open row began, ends the handle it names then;
/// - a removed agent (`<handle>~<id>`) held `<handle>` until their removal, then holds `<handle>~<id>`;
/// - a rename nothing recorded (their handle now not the one they held last) is taken to be now, the handle given up
///   held until then: it was held at least until the last time anything said so, and its holder is the only one known.
///
/// Then no two parties hold one handle at once: where two rows of it overlap, a time that was guessed (a rename
/// nothing recorded, a removal no workspace served knows) gives way to one known, and otherwise the later holder took
/// it when the earlier gave it up. Running it again changes nothing. The number of parties whose rows changed.
pub async fn reconcile(accounts: &Db, removed: &HashMap<Id, Timestamp>, now: Timestamp) -> turso::Result<usize> {
    let conn = accounts.conn().await;
    let mut users = Vec::new();
    let mut rows = conn.query("SELECT id, lower(username), created_at FROM users", ()).await?;
    while let Some(row) = rows.next().await? {
        users.push(Account { id: row.get(0)?, handle: row.get(1)?, created: row.get(2)? });
    }
    drop(rows);
    let mut stored = Vec::new();
    let mut rows = conn.query("SELECT user_id, handle, since, until FROM handle_history ORDER BY since, rowid", ()).await?;
    while let Some(row) = rows.next().await? {
        stored.push(Span { user: row.get(0)?, handle: row.get(1)?, since: row.get(2)?, until: row.get(3)?, guessed: false });
    }
    drop(rows);
    let mut renames = Vec::new();
    let mut rows = conn.query("SELECT user_id, lower(handle), until FROM retired_handles", ()).await?;
    while let Some(row) = rows.next().await? {
        renames.push((row.get::<Id>(0)?, row.get::<String>(1)?, row.get::<Timestamp>(2)? - KEPT_BEFORE));
    }
    drop(rows);
    let rebuilt = rebuilt(&users, &stored, &renames, removed, now);
    let changed: Vec<Id> = users.iter().map(|u| u.id).filter(|id| spans_of(&stored, *id) != spans_of(&rebuilt, *id)).collect();
    if changed.is_empty() {
        return Ok(0);
    }
    conn.execute("BEGIN", ()).await?;
    let written = async {
        for user in &changed {
            conn.execute("DELETE FROM handle_history WHERE user_id = ?1", [*user]).await?;
            for span in rebuilt.iter().filter(|s| s.user == *user) {
                conn.execute(
                    "INSERT INTO handle_history (user_id, handle, since, until) VALUES (?1, ?2, ?3, ?4)",
                    (span.user, span.handle.as_str(), span.since, span.until),
                )
                .await?;
            }
        }
        Ok::<_, turso::Error>(())
    }
    .await;
    match written {
        Ok(()) => conn.execute("COMMIT", ()).await?,
        Err(e) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            return Err(e);
        }
    };
    Ok(changed.len())
}

/// An account, as `reconcile` reads it: its handle now (in lowercase), and when it was made.
struct Account {
    id: Id,
    handle: String,
    created: Timestamp,
}

/// A row, as `reconcile` works it: whether its `until` was guessed (see `untangle`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Span {
    user: Id,
    handle: String,
    since: Timestamp,
    until: Option<Timestamp>,
    guessed: bool,
}

/// The rows of `user`, as written (in a stable order, what was guessed not told).
fn spans_of(spans: &[Span], user: Id) -> Vec<(&str, Timestamp, Option<Timestamp>)> {
    let mut found: Vec<_> = spans.iter().filter(|s| s.user == user).map(|s| (s.handle.as_str(), s.since, s.until)).collect();
    found.sort();
    found
}

/// Every row, brought up to date (see `reconcile`): `renames` are what a version before recorded, each party's handle
/// given up and when.
fn rebuilt(
    users: &[Account],
    stored: &[Span],
    renames: &[(Id, String, Timestamp)],
    removed: &HashMap<Id, Timestamp>,
    now: Timestamp,
) -> Vec<Span> {
    let mut all = Vec::new();
    for user in users {
        let mine: Vec<&Span> = stored.iter().filter(|s| s.user == user.id).collect();
        let open = mine.iter().rposition(|s| s.until.is_none());
        // Where what is known of them ends: their open row (its handle, since when), else their last row's end, else
        // their account's making.
        let (mut held, mut since) = match open {
            Some(i) => (Some(mine[i].handle.clone()), mine[i].since),
            None => (None, mine.last().and_then(|s| s.until).unwrap_or(user.created)),
        };
        let mut unread: Vec<(&str, Timestamp)> = renames
            .iter()
            .filter(|(id, _, _)| *id == user.id)
            .map(|(_, handle, at)| (handle.as_str(), (*at).min(now)))
            .filter(|(_, at)| if mine.is_empty() { *at >= since } else { *at > since })
            .collect();
        if unread.is_empty() && held.as_deref() == Some(user.handle.as_str()) {
            all.extend(mine.into_iter().cloned());
            continue;
        }
        unread.sort_by_key(|(_, at)| *at);
        all.extend(mine.iter().enumerate().filter(|(i, _)| Some(*i) != open).map(|(_, s)| (*s).clone()));
        let mut give_up = |handle: String, from: Timestamp, until: Timestamp, guessed: bool| {
            if from < until {
                all.push(Span { user: user.id, handle, since: from, until: Some(until), guessed });
            }
        };
        for (handle, at) in unread {
            // (A handle held then that is not the one given up was given up for it unrecorded, before.)
            let guessed = held.as_deref().is_some_and(|h| h != handle);
            give_up(held.take().unwrap_or_else(|| handle.to_owned()), since, at, guessed);
            since = at;
        }
        let (now_held, until, guessed) = match user.handle.split_once('~') {
            Some((base, _)) => match removed.get(&user.id) {
                Some(at) => (base, (*at).clamp(since, now.max(since)), false),
                None => (base, now.max(since), true),
            },
            None => (user.handle.as_str(), now.max(since), true),
        };
        match held {
            Some(h) if h == user.handle => {}
            // Held since their open row, or the last rename recorded, until now (or their removal), unrecorded.
            Some(h) => {
                let other = h != now_held;
                give_up(h, since, until, guessed || other);
                since = until;
            }
            // A removed agent, their handle then unrecorded: held until their removal.
            None if now_held != user.handle => {
                give_up(now_held.to_owned(), since, until, guessed);
                since = until;
            }
            None => {}
        }
        all.push(Span { user: user.id, handle: user.handle.clone(), since, until: None, guessed: false });
    }
    // The rows of parties no longer here (none), as they were.
    all.extend(stored.iter().filter(|s| !users.iter().any(|u| u.id == s.user)).cloned());
    untangle(&mut all);
    all
}

/// Makes sure no two parties hold one handle at once: where a row of a handle ends after another party's row of it
/// begins, the earlier row ends then if its end was guessed, else the later begins when the earlier ended (a row left
/// empty goes). Two rows open (two parties holding one handle now) are left as they are.
fn untangle(spans: &mut Vec<Span>) {
    loop {
        spans.sort_by(|a, b| (a.handle.as_str(), a.since, a.user).cmp(&(b.handle.as_str(), b.since, b.user)));
        let mut changed = false;
        for i in 0..spans.len() {
            for j in i + 1..spans.len() {
                if spans[j].handle != spans[i].handle {
                    break;
                }
                let Some(until) = spans[i].until else { continue };
                if spans[j].user == spans[i].user || spans[j].since >= until {
                    continue;
                }
                if spans[i].guessed {
                    spans[i].until = Some(spans[j].since);
                } else {
                    spans[j].since = until;
                }
                changed = true;
            }
        }
        spans.retain(|s| s.until.is_none_or(|until| s.since < until));
        if !changed {
            return;
        }
    }
}

/// Who held each handle when, as told among some parties (a workspace's): to tell whose a handle was at a time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Holders {
    /// Every row of the installation, by handle, oldest first.
    by_handle: HashMap<String, Vec<Held>>,
    /// The parties told of.
    parties: HashSet<Id>,
}

impl Holders {
    /// The holders of the handles of `history` (the installation's), told among the parties `parties` (each by their
    /// id and their handle now). A party with no row (made before rows were kept for everyone, a test's) is held to
    /// have had their handle now since their account was made.
    pub fn of(history: &[Held], parties: &[(Id, &str)]) -> Self {
        let mut by_handle: HashMap<String, Vec<Held>> = HashMap::new();
        for held in history {
            by_handle.entry(held.handle.to_lowercase()).or_default().push(held.clone());
        }
        for (id, handle) in parties {
            if !history.iter().any(|h| h.user == *id) {
                let held =
                    Held { user: *id, handle: handle.to_lowercase(), since: Timestamp::MIN, until: None, at_creation: true };
                by_handle.entry(held.handle.clone()).or_default().push(held);
            }
        }
        for rows in by_handle.values_mut() {
            rows.sort_by_key(|h| (h.since, h.user));
        }
        Self { by_handle, parties: parties.iter().map(|(id, _)| *id).collect() }
    }

    /// Whether anyone of them ever held `handle`.
    pub fn known(&self, handle: &str) -> bool {
        self.by_handle.get(&handle.to_lowercase()).is_some_and(|rows| rows.iter().any(|h| self.parties.contains(&h.user)))
    }

    /// Who held `handle` at `at`, if one of them: the one who held it then. Before anyone did, the first who held it,
    /// if their account was made with it (a commit older than the handle here, brought in from elsewhere, is theirs);
    /// when it was free, or its first holder known took it later (who held it before is not known), no one.
    pub fn holder(&self, handle: &str, at: Timestamp) -> Option<Id> {
        let rows = self.by_handle.get(&handle.to_lowercase())?;
        let user = match rows.iter().rev().find(|h| h.since <= at && h.until.is_none_or(|until| at < until)) {
            Some(held) => held.user,
            None => rows.first().filter(|first| at < first.since && first.at_creation)?.user,
        };
        self.parties.contains(&user).then_some(user)
    }

    /// The handle `user` held at `at`, if any.
    pub fn held_by(&self, user: Id, at: Timestamp) -> Option<&str> {
        self.by_handle
            .values()
            .flatten()
            .find(|h| h.user == user && h.since <= at && h.until.is_none_or(|until| at < until))
            .map(|h| h.handle.as_str())
    }

    /// The handles `user` held, oldest first, each with whether it was theirs from the start: the first anyone held of
    /// it, and their account was made with it (what was made under it before is theirs too, see `holder`).
    pub fn of_user(&self, user: Id) -> Vec<(&Held, bool)> {
        let mut found: Vec<(&Held, bool)> = self
            .by_handle
            .values()
            .flat_map(|rows| rows.iter().enumerate().filter(|(_, h)| h.user == user).map(|(i, h)| (h, i == 0 && h.at_creation)))
            .collect();
        found.sort_by_key(|(h, _)| h.since);
        found
    }

    /// Every row of the handles they held, in a stable order (what the published copies are made from: see `mirror`).
    pub fn print(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .by_handle
            .values()
            .filter(|rows| rows.iter().any(|h| self.parties.contains(&h.user)))
            .flatten()
            .map(|h| format!("{} {} {} {:?} {}", h.handle, h.user, h.since, h.until, h.at_creation))
            .collect();
        lines.sort();
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(user: Id, handle: &str, since: Timestamp, until: Option<Timestamp>, at_creation: bool) -> Held {
        Held { user, handle: handle.into(), since, until, at_creation }
    }

    #[test]
    fn a_handle_is_its_holder_s_at_the_time() {
        // Aria (1), made at 100 as @aria, is @ari since 200; Bo (2) took @aria at 300; Cy (3) has no row; Di (4), made
        // at 50 under a handle no row tells, is @di since 400; Eve (5) is no party here.
        let history = [
            held(1, "aria", 100, Some(200), true),
            held(1, "ari", 200, None, false),
            held(2, "aria", 300, None, false),
            held(4, "di", 400, None, false),
            held(5, "eve", 10, None, true),
        ];
        let holders = Holders::of(&history, &[(1, "ari"), (2, "aria"), (3, "cy"), (4, "di")]);
        assert_eq!(holders.holder("aria", 150), Some(1));
        assert_eq!(holders.holder("ARIA", 199), Some(1));
        // Free between: no one's; then Bo's.
        assert_eq!(holders.holder("aria", 250), None);
        assert_eq!(holders.holder("aria", 300), Some(2));
        assert_eq!(holders.holder("ari", 250), Some(1));
        // Before anyone held it: its first holder's if their account was made with it, else no one's (who held it
        // before them is not known).
        assert_eq!(holders.holder("aria", 0), Some(1));
        assert_eq!(holders.holder("ari", 0), None);
        assert_eq!(holders.holder("di", 100), None);
        // A party with no row has always had their handle; a handle no one held is no one's, and one held only by
        // someone who is no party here, no one's here.
        assert_eq!(holders.holder("cy", 0), Some(3));
        assert_eq!(holders.holder("nobody", 0), None);
        assert_eq!(holders.holder("eve", 20), None);
        assert!(holders.known("aria") && !holders.known("nobody") && !holders.known("eve"));
        let aria: Vec<(&str, bool)> = holders.of_user(1).into_iter().map(|(h, first)| (h.handle.as_str(), first)).collect();
        assert_eq!(aria, [("aria", true), ("ari", false)]);
        assert_eq!(holders.of_user(2).into_iter().map(|(_, first)| first).collect::<Vec<_>>(), [false]);
        // Only the parties given are told of, though the rows of others still say when a handle was theirs.
        let bo_alone = Holders::of(&history, &[(2, "aria")]);
        assert_eq!(bo_alone.holder("aria", 150), None);
        assert_eq!(bo_alone.holder("aria", 0), None);
        assert_eq!(bo_alone.holder("aria", 300), Some(2));
    }

    fn span(user: Id, handle: &str, since: Timestamp, until: Option<Timestamp>, guessed: bool) -> Span {
        Span { user, handle: handle.into(), since, until, guessed }
    }

    #[test]
    fn no_two_parties_hold_one_handle_at_once() {
        // Known times win over guessed ones: Ada's @x until now was guessed, Bo took it at 700; Cy's @y until 500 is
        // known, Di's @y since 100 was taken since her account was made.
        let mut spans = vec![
            span(1, "x", 100, Some(1000), true),
            span(2, "x", 700, None, false),
            span(3, "y", 50, Some(500), false),
            span(4, "y", 100, None, false),
            span(5, "z", 10, Some(20), false),
            span(6, "z", 15, Some(18), false),
        ];
        untangle(&mut spans);
        let rows: Vec<_> = spans.iter().map(|s| (s.user, s.handle.as_str(), s.since, s.until)).collect();
        assert_eq!(
            rows,
            [
                (1, "x", 100, Some(700)),
                (2, "x", 700, None),
                (3, "y", 50, Some(500)),
                (4, "y", 500, None),
                (5, "z", 10, Some(20))
            ]
        );
    }
}
