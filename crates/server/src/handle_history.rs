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
    /// Whether it is the handle the party's account was made with: their first row, from their account's making
    /// (written as it was made, or brought in from what came before; see `Holders::holder` for what was made under it
    /// before).
    pub at_creation: bool,
    /// The workspace of the agent who held it (none: a person's, or not known). An agent's handle is its workspace's
    /// alone: agents of two workspaces may hold one at once (see `may_share`).
    pub workspace: Option<Id>,
}

impl Held {
    /// Whether it covers `at`.
    fn covers(&self, at: Timestamp) -> bool {
        self.since <= at && self.until.is_none_or(|until| at < until)
    }
}

/// Whether two rows of one handle, held in the workspaces `a` and `b` (see `Held::workspace`), may be held at once:
/// by agents of two workspaces. A person's handle is the installation's, so a person's row never shares one.
fn may_share(a: Option<Id>, b: Option<Id>) -> bool {
    a.zip(b).is_some_and(|(a, b)| a != b)
}

/// Every handle held on the installation, oldest first.
pub async fn all(accounts: &Db) -> ApiResult<Vec<Held>> {
    let conn = accounts.conn().await;
    let mut rows = conn
        .query(
            "SELECT user_id, handle, since, until, from_creation, workspace_id FROM handle_history ORDER BY since, user_id",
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
            workspace: row.get(5)?,
        });
    }
    Ok(all)
}

/// `user` takes `handle` at `at`, as their account is made with it (an agent's, in `workspace`).
pub async fn taken(
    conn: &turso::Connection,
    user: Id,
    handle: &str,
    at: Timestamp,
    workspace: Option<Id>,
) -> turso::Result<()> {
    let handle = handle.to_lowercase();
    conn.execute(
        "INSERT INTO handle_history (user_id, handle, since, from_creation, workspace_id) VALUES (?1, ?2, ?3, 1, ?4)",
        (user, handle.as_str(), at, workspace),
    )
    .await?;
    free_for_the_version_before(conn, &[&handle]).await
}

/// `user` gives up `old` for `new` at `at` (renamed, or removed: before their account loses its workspace). A party
/// with no row yet (made before rows were kept for everyone, a test's) is held to have had `old` since their account
/// was made, as the handle it was made with.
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
            "INSERT INTO handle_history (user_id, handle, since, until, from_creation, workspace_id)
             SELECT id, ?2, MIN(created_at, ?3), ?3, 1, CASE WHEN is_agent = 1 THEN workspace_id END FROM users WHERE id = ?1",
            (user, old.as_str(), at),
        )
        .await?;
    }
    conn.execute(
        "INSERT INTO handle_history (user_id, handle, since, workspace_id)
         SELECT id, ?2, ?3, CASE WHEN is_agent = 1 THEN workspace_id END FROM users WHERE id = ?1",
        (user, new.as_str(), at),
    )
    .await?;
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
/// with the agents each workspace of the installation has, and when each removed was (`users.removed_at`), those not
/// served (archived, or that failed to open) read from their database as it is. A workspace that cannot be read is said
/// in the log, and the removals only it knows are guessed until a later start reads them; what fails to be written
/// changes nothing, and the next start tries again.
pub async fn settle(install: &crate::workspaces::Installation) {
    let mut removed: HashMap<Id, Timestamp> = HashMap::new();
    let mut homes: HashMap<Id, Id> = HashMap::new();
    let mut found = |workspace: Id, agents: Vec<(Id, Option<Timestamp>)>| {
        for (agent, at) in agents {
            homes.insert(agent, workspace);
            if let Some(at) = at {
                removed.entry(agent).and_modify(|first| *first = (*first).min(at)).or_insert(at);
            }
        }
    };
    let served = install.all();
    let listed = crate::accounts::workspaces(&install.accounts).await.unwrap_or_else(|e| {
        tracing::warn!("The installation's workspaces could not be listed, to read their removals: {e:?}");
        Vec::new()
    });
    for row in &listed {
        let read = match served.iter().find(|s| s.workspace.id == row.id) {
            Some(state) => agents_in(&state.db).await.map_err(|e| e.to_string()),
            None => match served.first().and_then(|first| crate::workspaces::layout_for(&first.layout, row)) {
                Some(layout) if layout.database().is_file() => match Db::open_as_is(&layout.database().to_string_lossy()).await
                {
                    Ok(db) => agents_in(&db).await.map_err(|e| e.to_string()),
                    Err(e) => Err(format!("{e:#}")),
                },
                _ => Err("it has no database".to_owned()),
            },
        };
        match read {
            Ok(agents) => found(row.id, agents),
            Err(e) => tracing::warn!(
                "The agents removed from the workspace {} could not be read (when each gave up its handle is guessed until \\
                 they are): {e}",
                row.slug
            ),
        }
    }
    for state in served.iter().filter(|s| !listed.iter().any(|row| row.id == s.workspace.id)) {
        match agents_in(&state.db).await {
            Ok(agents) => found(state.workspace.id, agents),
            Err(e) => tracing::warn!("The agents removed from a workspace could not be read (guessed until they are): {e}"),
        }
    }
    match reconcile(&install.accounts, &removed, &homes, crate::db::now()).await {
        Ok(0) => {}
        Ok(parties) => tracing::info!("Which handles were held when was brought up to date for {parties} parties"),
        Err(e) => tracing::warn!("Which handles were held when was not brought up to date (the next start tries again): {e}"),
    }
}

/// The agents of a workspace (its database), each with when it was removed, if it was.
async fn agents_in(workspace: &Db) -> turso::Result<Vec<(Id, Option<Timestamp>)>> {
    let conn = workspace.conn().await;
    let mut rows = conn.query("SELECT id, removed_at FROM users WHERE is_agent = 1", ()).await?;
    let mut found = Vec::new();
    while let Some(row) = rows.next().await? {
        found.push((row.get(0)?, row.get(1)?));
    }
    Ok(found)
}

/// Brings the rows up to date with the accounts as they are at `now`, the agents removed being `removed` (when each
/// was): whatever this version did not write itself. That is the handles of before this table, and whatever a version
/// before did on this data, brought back by a rollback (it writes no row, and a new account, a rename or a removal it
/// made shows only in the accounts). For each party:
///
/// - each rename a version before recorded (`retired_handles`: given up `KEPT_BEFORE` before its `until`; one whose
///   time is still to come is read once it has come) ends the handle it names then: after their open row began, as
///   what happened since; before, it puts right what was guessed (an end no record told, or when the handle of their
///   first row brought in from before was taken, never known);
/// - a removed agent (`<handle>~<id>`) held `<handle>` until their removal, then holds `<handle>~<id>`;
/// - a rename nothing recorded (their handle now not the one they held last) is taken to be now, the handle given up
///   held until then: it was held at least until the last time anything said so, and its holder is the only one known;
/// - a party with no row holds their handle since their account was made.
///
/// What was guessed (a rename nothing recorded, a removal no workspace could tell) is kept as such (`guessed`), and
/// replaced by the time a later start knows (a removal read then). Each agent's rows say its workspace (its account's,
/// else `homes`', the workspace that has it: a removed agent's account says none). Then no two parties hold one handle
/// at once, but agents of two workspaces (see `may_share`): where two rows of it overlap, a guessed end gives way to
/// the other party's start, and otherwise the later holder took it when the earlier gave it up (an open row, whose
/// start was guessed, begins once a row of another's ends). A party's first row is the handle their account was made
/// with when it begins at their account's making (`Held::at_creation`), whether this version wrote it or brought it
/// in: what they made under it before is theirs, as a new account's is, unless someone held it before them (see
/// `Holders::holder`). Running it again changes nothing. The number of parties whose rows changed.
pub async fn reconcile(
    accounts: &Db,
    removed: &HashMap<Id, Timestamp>,
    homes: &HashMap<Id, Id>,
    now: Timestamp,
) -> turso::Result<usize> {
    let conn = accounts.conn().await;
    let mut users = Vec::new();
    let mut rows = conn.query("SELECT id, lower(username), created_at, is_agent, workspace_id FROM users", ()).await?;
    while let Some(row) = rows.next().await? {
        let id: Id = row.get(0)?;
        let home = match row.get::<i64>(3)? {
            0 => None,
            _ => row.get::<Option<Id>>(4)?.or_else(|| homes.get(&id).copied()),
        };
        users.push(Account { id, handle: row.get(1)?, created: row.get(2)?, home });
    }
    drop(rows);
    let mut stored = Vec::new();
    let mut rows = conn
        .query(
            "SELECT user_id, handle, since, until, guessed, from_creation, workspace_id FROM handle_history
             ORDER BY since, rowid",
            (),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        stored.push(Span {
            user: row.get(0)?,
            handle: row.get(1)?,
            since: row.get(2)?,
            until: row.get(3)?,
            guessed: row.get::<i64>(4)? != 0,
            from_creation: row.get::<i64>(5)? != 0,
            workspace: row.get(6)?,
        });
    }
    drop(rows);
    let mut renames = Vec::new();
    let mut rows = conn.query("SELECT user_id, lower(handle), until FROM retired_handles", ()).await?;
    while let Some(row) = rows.next().await? {
        renames.push((row.get::<Id>(0)?, row.get::<String>(1)?, row.get::<Timestamp>(2)?.saturating_sub(KEPT_BEFORE)));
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
                    "INSERT INTO handle_history (user_id, handle, since, until, guessed, from_creation, workspace_id)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    (
                        span.user,
                        span.handle.as_str(),
                        span.since,
                        span.until,
                        i64::from(span.guessed),
                        i64::from(span.from_creation),
                        span.workspace,
                    ),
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

/// An account, as `reconcile` reads it: its handle now (in lowercase), when it was made, and an agent's workspace (if
/// known).
struct Account {
    id: Id,
    handle: String,
    created: Timestamp,
    home: Option<Id>,
}

/// A row, as `reconcile` works it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Span {
    user: Id,
    handle: String,
    since: Timestamp,
    until: Option<Timestamp>,
    /// Whether its end was guessed (see `untangle`), for a known time to replace.
    guessed: bool,
    /// Whether it is the handle the account was made with, written as it was.
    from_creation: bool,
    /// The workspace of the agent who held it (see `Held::workspace`).
    workspace: Option<Id>,
}

impl Span {
    /// `user` holds `handle` from `since` until `until`.
    fn of(user: Id, handle: &str, since: Timestamp, until: Option<Timestamp>, guessed: bool) -> Self {
        Self { user, handle: handle.to_owned(), since, until, guessed, from_creation: false, workspace: None }
    }

    /// Whether it covers `at`.
    fn covers(&self, at: Timestamp) -> bool {
        self.since <= at && self.until.is_none_or(|until| at < until)
    }
}

/// A row as written: its handle, since, until, whether its end was guessed, whether from the account's making, and the
/// agent's workspace.
type Written<'a> = (&'a str, Timestamp, Option<Timestamp>, bool, bool, Option<Id>);

/// The rows of `user`, as written (in a stable order).
fn spans_of(spans: &[Span], user: Id) -> Vec<Written<'_>> {
    let mut found: Vec<_> = spans
        .iter()
        .filter(|s| s.user == user)
        .map(|s| (s.handle.as_str(), s.since, s.until, s.guessed, s.from_creation, s.workspace))
        .collect();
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
        let mut mine: Vec<Span> = stored.iter().filter(|s| s.user == user.id).cloned().collect();
        let mut recorded: Vec<(&str, Timestamp)> = renames
            .iter()
            .filter(|(id, _, at)| *id == user.id && *at <= now)
            .map(|(_, handle, at)| (handle.as_str(), *at))
            .collect();
        recorded.sort_by_key(|(_, at)| *at);
        // Where what is known of them ends: their open row's start, else their last row's end, else their account's
        // making. A rename recorded after it happened since; one before puts right what was guessed.
        let known_until = match mine.iter().rposition(|s| s.until.is_none()) {
            Some(i) => mine[i].since,
            None => mine.iter().filter_map(|s| s.until).max().unwrap_or(user.created),
        };
        let mut unread = Vec::new();
        for (handle, at) in recorded {
            if mine.iter().any(|s| s.handle == handle && s.until == Some(at)) {
                continue;
            }
            if mine.is_empty() || at > known_until {
                if at >= user.created {
                    unread.push((handle, at));
                }
            } else {
                put_right(&mut mine, user.id, handle, at);
            }
        }
        // A removal now known ends the handle held until a time guessed.
        if let Some((base, _)) = user.handle.split_once('~')
            && let Some(&at) = removed.get(&user.id)
        {
            mine.sort_by_key(|s| s.since);
            let open = mine.iter().rposition(|s| s.until.is_none() && s.handle == user.handle);
            if let Some(k) = open.filter(|k| *k > 0)
                && mine[k - 1].guessed
                && mine[k - 1].handle == base
            {
                let at = at.clamp(mine[k - 1].since, now.max(mine[k - 1].since));
                (mine[k - 1].until, mine[k - 1].guessed, mine[k].since) = (Some(at), false, at);
            }
        }
        mine.sort_by_key(|s| s.since);
        let mut current = mine.iter().rposition(|s| s.until.is_none()).map(|i| mine.remove(i));
        let mut since = current.as_ref().map_or(known_until, |c| c.since);
        let close = |span: Span, until: Timestamp, guessed: bool, mine: &mut Vec<Span>| {
            if span.since < until {
                mine.push(Span { until: Some(until), guessed, ..span });
            }
        };
        for (handle, at) in unread {
            match current.take() {
                // (A handle held then that is not the one given up was given up for it unrecorded, before.)
                Some(held) => {
                    let guessed = held.handle != handle;
                    close(held, at, guessed, &mut mine);
                }
                None => close(Span::of(user.id, handle, since, None, false), at, false, &mut mine),
            }
            since = at;
        }
        let (now_held, until, guessed) = match user.handle.split_once('~') {
            Some((base, _)) => match removed.get(&user.id) {
                Some(at) => (base, (*at).clamp(since, now.max(since)), false),
                None => (base, now.max(since), true),
            },
            None => (user.handle.as_str(), now.max(since), true),
        };
        match current {
            Some(held) if held.handle == user.handle => {
                mine.push(held);
                all.extend(mine);
                continue;
            }
            // Held since their open row, or the last rename recorded, until now (or their removal), unrecorded.
            Some(held) => {
                let other = held.handle != now_held;
                close(held, until, guessed || other, &mut mine);
                since = until;
            }
            // A removed agent, their handle then unrecorded: held until their removal.
            None if now_held != user.handle => {
                close(Span::of(user.id, now_held, since, None, false), until, guessed, &mut mine);
                since = until;
            }
            None => {}
        }
        mine.push(Span::of(user.id, &user.handle, since, None, false));
        all.extend(mine);
    }
    // Each agent's rows in its workspace (as its rows said it, when nothing else does).
    for user in users {
        let home = user.home.or_else(|| stored.iter().find(|s| s.user == user.id && s.workspace.is_some())?.workspace);
        for span in all.iter_mut().filter(|s| s.user == user.id) {
            span.workspace = home;
        }
    }
    // The rows of parties no longer here (none), as they were.
    all.extend(stored.iter().filter(|s| !users.iter().any(|u| u.id == s.user)).cloned());
    untangle(&mut all);
    // Each party's first row is the handle their account was made with, when it begins as their account was made.
    for user in users {
        let first = all.iter().filter(|s| s.user == user.id).map(|s| s.since).min();
        for span in all.iter_mut().filter(|s| s.user == user.id) {
            span.from_creation = Some(span.since) == first && span.since <= user.created;
        }
    }
    all
}

/// Puts right the rows of `user` (`mine`) with a rename recorded within them: they gave up `handle` at `at`. A row of
/// that handle whose end was guessed ends then (and the next begins then); a first row of another handle (one this
/// version wrote begins after any rename the version before recorded, so it was brought in from before, when they
/// took it never known) began then, `handle` held before it, from their account's making. Anything else stays as
/// written, this version's rows telling what happened as it did.
fn put_right(mine: &mut Vec<Span>, user: Id, handle: &str, at: Timestamp) {
    mine.sort_by_key(|s| s.since);
    let Some(i) = mine.iter().position(|s| s.covers(at)) else { return };
    if mine[i].handle == handle {
        if let Some(guessed) = mine[i].until.filter(|_| mine[i].guessed) {
            (mine[i].until, mine[i].guessed) = (Some(at), false);
            if let Some(next) = mine[i + 1..].iter_mut().find(|s| s.since == guessed) {
                next.since = at;
            }
        }
    } else if i == 0 && mine[0].since < at {
        let before = Span::of(user, handle, mine[0].since, Some(at), false);
        mine[0].since = at;
        mine.insert(0, before);
    }
}

/// Makes sure no two parties hold one handle at once (but agents of two workspaces, see `may_share`): where a row of a
/// handle ends after another party's row of it begins, the earlier row ends then if its end was guessed, else the
/// later begins when the earlier ended (a row left empty goes). An open row (held now) begun before another party's
/// row of it that ended begins when that one ended: the other gave it up, so it was taken after, whatever was guessed
/// of when. Two rows open (two parties holding one handle now) are left as they are.
fn untangle(spans: &mut Vec<Span>) {
    loop {
        spans.sort_by(|a, b| (a.handle.as_str(), a.since, a.user).cmp(&(b.handle.as_str(), b.since, b.user)));
        let mut changed = false;
        for i in 0..spans.len() {
            for j in i + 1..spans.len() {
                if spans[j].handle != spans[i].handle {
                    break;
                }
                if spans[j].user == spans[i].user || may_share(spans[i].workspace, spans[j].workspace) {
                    continue;
                }
                let Some(until) = spans[i].until else {
                    if let Some(ended) = spans[j].until.filter(|ended| *ended > spans[i].since) {
                        spans[i].since = ended;
                        changed = true;
                    }
                    continue;
                };
                if spans[j].since >= until {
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
                let held = Held {
                    user: *id,
                    handle: handle.to_lowercase(),
                    since: Timestamp::MIN,
                    until: None,
                    at_creation: true,
                    workspace: None,
                };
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

    /// Who held `handle` at `at`, if one of them: the one of them who held it then (another workspace's agent may hold
    /// it too, see `may_share`). Before anyone did, the first of them who held it, if their account was made with it
    /// and no one held it before who could not have shared it (a commit older than the handle here, brought in from
    /// elsewhere, is theirs); when it was free, or its first holder known took it later (who held it before is not
    /// known), no one.
    pub fn holder(&self, handle: &str, at: Timestamp) -> Option<Id> {
        let rows = self.by_handle.get(&handle.to_lowercase())?;
        let theirs = || rows.iter().filter(|h| self.parties.contains(&h.user));
        if let Some(held) = theirs().rfind(|h| h.covers(at)) {
            return Some(held.user);
        }
        let first = theirs().next().filter(|first| at < first.since && self.first(first))?;
        Some(first.user)
    }

    /// Whether `held` was its handle's first row, the handle its account was made with: no one held it before who
    /// could not have shared it (see `may_share`).
    fn first(&self, held: &Held) -> bool {
        held.at_creation
            && self
                .by_handle
                .get(&held.handle)
                .into_iter()
                .flatten()
                .all(|other| other == held || other.since >= held.since || may_share(other.workspace, held.workspace))
    }

    /// Whom `handle` names in what was made at `at`, if one of them: its holder then (see `holder`), else who gave it up
    /// last before then, if no one took it in between (see `gave_up`: a session begun before they were renamed still
    /// writes it). What every commit's handle is read by, in an address at the server's host or an `Author:`/`Asked-by:`
    /// line.
    pub fn named(&self, handle: &str, at: Timestamp) -> Option<Id> {
        self.holder(handle, at).or_else(|| self.gave_up(handle, at))
    }

    /// Who of them gave up `handle` last, at or before `at`, if no one else took it from then until `at` (another
    /// workspace's agent aside, see `may_share`): what they still made under it then (in a session begun before) is
    /// theirs. It stays so once someone takes it: whoever takes it later names it only from when they took it, so
    /// whose a commit is never changes after it was made. Their own later rows of it (a handle taken back) take nothing
    /// from them.
    pub fn gave_up(&self, handle: &str, at: Timestamp) -> Option<Id> {
        let rows = self.by_handle.get(&handle.to_lowercase())?;
        let last = rows
            .iter()
            .filter(|h| self.parties.contains(&h.user) && h.until.is_some_and(|until| until <= at))
            .max_by_key(|h| h.until)?;
        let end = last.until?;
        let taken = rows.iter().any(|h| {
            h.user != last.user && h.since <= at && h.until.is_none_or(|until| until > end) && !may_share(h.workspace, last.workspace)
        });
        (!taken).then_some(last.user)
    }

    /// The handle `user` held at `at`, if any: the one whose holder `holder` says they were then (before their
    /// account was made, the handle it was made with, if it was that handle's first).
    pub fn held_by(&self, user: Id, at: Timestamp) -> Option<&str> {
        let mine = || self.by_handle.values().flatten().filter(move |h| h.user == user);
        if let Some(held) = mine().find(|h| h.covers(at)) {
            return Some(held.handle.as_str());
        }
        mine().filter(|h| h.at_creation).find(|h| self.holder(&h.handle, at) == Some(user)).map(|h| h.handle.as_str())
    }

    /// The handles `user` held, oldest first, each with whether it was theirs from the start: its first row, the
    /// handle their account was made with (what was made under it before is theirs too, see `holder`).
    pub fn of_user(&self, user: Id) -> Vec<(&Held, bool)> {
        let mut found: Vec<(&Held, bool)> =
            self.by_handle.values().flatten().filter(|h| h.user == user).map(|h| (h, self.first(h))).collect();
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
            .map(|h| format!("{} {} {} {:?} {} {:?}", h.handle, h.user, h.since, h.until, h.at_creation, h.workspace))
            .collect();
        lines.sort();
        lines
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(user: Id, handle: &str, since: Timestamp, until: Option<Timestamp>, at_creation: bool) -> Held {
        Held { user, handle: handle.into(), since, until, at_creation, workspace: None }
    }

    /// An agent's row, in `workspace`.
    fn agent(user: Id, workspace: Id, handle: &str, since: Timestamp, until: Option<Timestamp>, at_creation: bool) -> Held {
        Held { workspace: Some(workspace), ..held(user, handle, since, until, at_creation) }
    }

    #[test]
    fn agents_of_two_workspaces_hold_one_handle_at_once() {
        // The first workspace's agent Aria (1), made @aria at 100, is @ari since 500; the second's (2) was made @aria at
        // 200. The first's agent Xi (5), made @x at 100, is @xi since 300; the second's (6) was made @x at 400. The
        // first's agent Zed (8), made @z at 100, is @zed since 300, and Pat (9), a person of the second, took @z at 400.
        let history = [
            agent(1, 1, "aria", 100, Some(500), true),
            agent(1, 1, "ari", 500, None, false),
            agent(2, 2, "aria", 200, None, true),
            agent(5, 1, "x", 100, Some(300), true),
            agent(5, 1, "xi", 300, None, false),
            agent(6, 2, "x", 400, None, true),
            agent(8, 1, "z", 100, Some(300), true),
            agent(8, 1, "zed", 300, None, false),
            held(9, "z", 400, None, false),
        ];
        let first = Holders::of(&history, &[(1, "ari"), (5, "xi"), (8, "zed")]);
        let second = Holders::of(&history, &[(2, "aria"), (6, "x"), (9, "z")]);
        // Each workspace's handle its own agent's, the other's holding it too.
        assert_eq!((first.holder("aria", 300), second.holder("aria", 300)), (Some(1), Some(2)));
        assert_eq!((first.holder("aria", 600), second.holder("aria", 600)), (None, Some(2)));
        // Before either was made, each its own's, as the handle it was made with (the other's row could be held at
        // once).
        assert_eq!((first.holder("aria", 50), second.holder("aria", 150)), (Some(1), Some(2)));
        assert_eq!((first.held_by(1, 50), second.held_by(2, 150)), (Some("aria"), Some("aria")));
        // What Xi still makes under @x is its own: the other workspace's agent taking it takes nothing of the first's.
        assert_eq!(first.gave_up("x", 500), Some(5));
        // But a person taking @z did: no one's in the first workspace from then on, Zed's still before (what it made
        // under it after it gave it up, and before Pat took it).
        assert_eq!((first.gave_up("z", 350), first.gave_up("z", 500), first.holder("z", 500)), (Some(8), None, None));
        // Across the workspaces (the signers' list), each agent's @aria its first.
        let both = Holders::of(&history, &[(1, "ari"), (2, "aria")]);
        assert_eq!(
            both.of_user(2).into_iter().map(|(h, first)| (h.handle.as_str(), first)).collect::<Vec<_>>(),
            [("aria", true)]
        );
        assert!(both.of_user(1)[0].1);
        // Their rows stay as they are, as do a guessed end's.
        let mut spans = vec![
            Span { workspace: Some(1), ..span(1, "aria", 100, Some(500), false) },
            Span { workspace: Some(2), ..span(2, "aria", 200, None, false) },
            Span { workspace: Some(1), ..span(1, "q", 100, Some(1000), true) },
            Span { workspace: Some(2), ..span(2, "q", 700, None, false) },
        ];
        let before = spans.clone();
        untangle(&mut spans);
        spans.sort_by_key(|s| (s.handle.clone(), s.user));
        assert_eq!(spans, before);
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
        // Free between Aria and Bo: held by no one since Aria gave it up, until Bo took it, and what was made under it
        // then is hers (her last).
        assert_eq!((holders.gave_up("aria", 250), holders.named("aria", 250)), (Some(1), Some(1)));
        assert_eq!((holders.gave_up("aria", 150), holders.gave_up("aria", 300), holders.gave_up("ari", 0)), (None, None, None));
        let aria: Vec<(&str, bool)> = holders.of_user(1).into_iter().map(|(h, first)| (h.handle.as_str(), first)).collect();
        assert_eq!(aria, [("aria", true), ("ari", false)]);
        assert_eq!(holders.of_user(2).into_iter().map(|(_, first)| first).collect::<Vec<_>>(), [false]);
        // Only the parties given are told of, though the rows of others still say when a handle was theirs.
        let bo_alone = Holders::of(&history, &[(2, "aria")]);
        assert_eq!(bo_alone.holder("aria", 150), None);
        assert_eq!(bo_alone.holder("aria", 0), None);
        assert_eq!(bo_alone.holder("aria", 300), Some(2));
    }

    #[test]
    fn a_handle_held_now_was_taken_once_another_gave_it_up() {
        // Ada (1) holds @x now, since a time guessed (her account's making, at 100); Bo (2) held it from 300 until 500,
        // as recorded. Ada took it once Bo gave it up: whom the signers' list names for a commit of 400 is whom the
        // credit names, Bo.
        let mut spans = vec![span(1, "x", 100, None, false), span(2, "x", 300, Some(500), false)];
        untangle(&mut spans);
        let rows: Vec<_> = spans.iter().map(|s| (s.user, s.handle.as_str(), s.since, s.until)).collect();
        assert_eq!(rows, [(2, "x", 300, Some(500)), (1, "x", 500, None)]);
        let history: Vec<Held> = spans.iter().map(|s| held(s.user, &s.handle, s.since, s.until, s.user == 2)).collect();
        let holders = Holders::of(&history, &[(1, "x"), (2, "bo")]);
        assert_eq!((holders.holder("x", 400), holders.holder("x", 600)), (Some(2), Some(1)));
        let ada: Vec<_> = holders.of_user(1).into_iter().map(|(h, _)| (h.since, h.until)).collect();
        assert_eq!(ada, [(500, None)]);
        // Two open (two parties holding it now) stay as they are, as do another workspace's agent's.
        let mut spans = vec![
            span(3, "y", 100, None, false),
            span(4, "y", 300, None, false),
            Span { workspace: Some(1), ..span(5, "z", 100, None, false) },
            Span { workspace: Some(2), ..span(6, "z", 300, Some(500), false) },
        ];
        let before = spans.clone();
        untangle(&mut spans);
        assert_eq!(spans, before);
    }

    #[test]
    fn a_handle_given_up_names_its_last_holder_until_the_next_took_it() {
        // Ada (1), made @ada at 100, is @adele since 1000. Bo (2) takes @ada at 2000.
        let given_up = [held(1, "ada", 100, Some(1000), true), held(1, "adele", 1000, None, false)];
        let holders = Holders::of(&given_up, &[(1, "adele"), (2, "bo")]);
        // While no one has taken it, what is made under it is hers (a session begun before her rename still writes it).
        assert_eq!(
            (holders.holder("ada", 1500), holders.gave_up("ada", 1500), holders.named("ada", 1500)),
            (None, Some(1), Some(1))
        );
        assert_eq!((holders.gave_up("ada", 999), holders.named("ada", 999)), (None, Some(1)));
        let mut retaken = given_up.to_vec();
        retaken.push(held(2, "ada", 2000, None, false));
        let holders = Holders::of(&retaken, &[(1, "adele"), (2, "bo")]);
        // Once Bo took it, what was made under it before he did is still hers, as it was the moment it was made: whose
        // a commit is never changes after. Bo's from when he took it.
        assert_eq!((holders.gave_up("ada", 1500), holders.named("ada", 1500)), (Some(1), Some(1)));
        assert_eq!((holders.gave_up("ada", 1999), holders.named("ada", 2000)), (Some(1), Some(2)));
        assert_eq!((holders.gave_up("ada", 2500), holders.named("ada", 2500)), (None, Some(2)));
        assert_eq!(holders.named("ada", 500), Some(1));
        // Bo giving it up in turn: his from then, Ada's before he took it.
        retaken[2].until = Some(3000);
        let holders = Holders::of(&retaken, &[(1, "adele"), (2, "bo")]);
        assert_eq!((holders.named("ada", 1500), holders.named("ada", 3500)), (Some(1), Some(2)));
        // Someone who is no party here taking it ends hers all the same: from then, no one's here.
        let mut elsewhere = given_up.to_vec();
        elsewhere.push(held(5, "ada", 2000, None, false));
        let holders = Holders::of(&elsewhere, &[(1, "adele"), (2, "bo")]);
        assert_eq!((holders.named("ada", 1500), holders.named("ada", 2500)), (Some(1), None));
    }

    #[test]
    fn a_handle_taken_back_by_its_holder_stays_theirs_in_between() {
        // Ada (1), made @ada at 100, is @adele from 1000 until 2000, then @ada again.
        let history = [
            held(1, "ada", 100, Some(1000), true),
            held(1, "adele", 1000, Some(2000), false),
            held(1, "ada", 2000, None, false),
        ];
        let holders = Holders::of(&history, &[(1, "ada"), (2, "bo")]);
        // A commit made as @ada while she was @adele (a session begun before) is hers: her own later row of it takes
        // nothing from her.
        assert_eq!((holders.holder("ada", 1500), holders.named("ada", 1500)), (None, Some(1)));
        assert_eq!((holders.named("ada", 500), holders.named("ada", 2500), holders.named("adele", 2500)), (Some(1), Some(1), Some(1)));
    }

    fn span(user: Id, handle: &str, since: Timestamp, until: Option<Timestamp>, guessed: bool) -> Span {
        Span::of(user, handle, since, until, guessed)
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
