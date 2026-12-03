//! Time connected: how long each party has Polybius in front of them, like a phone's screen time. A person counts while
//! a page of theirs is open and visible (in the foreground), whether or not they touch it: each live connection says
//! whether its page is visible, which kind of device it is on, and which conversation it shows. An agent counts while a
//! turn of its runs, in the conversation it runs for. The server credits the time every few seconds, split evenly
//! between what is on screen at once, so two devices in front of someone never count twice. It keeps the time in
//! minute buckets per party, per conversation shown (0: none) and per kind of device (`phone`, `laptop` or `desktop`;
//! none for an agent); after 30 days the minutes are folded into their hours, and after 400 days they go.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use polybius_protocol::{Device, Id, Timestamp};

use crate::{AppState, db::{Db, RowIds}};

/// How often time is credited.
const TICK: Duration = Duration::from_secs(5);
/// How many ticks pass between two writes to the database.
const TICKS_PER_WRITE: u64 = 6;
/// The most time credited at once: a server that stalled does not credit its pause.
const MAX_GAP: i64 = 30_000;

pub const MINUTE: i64 = 60_000;
pub const HOUR: i64 = 60 * MINUTE;
pub const DAY: i64 = 24 * HOUR;
/// How long the minutes are kept as they are, before they are folded into their hours.
pub const MINUTES_KEPT: i64 = 30 * DAY;
/// How long anything is kept.
pub const KEPT: i64 = 400 * DAY;
/// The setting that says when the server began to record time connected.
pub const SINCE: &str = "connected_since";

/// An open page: whose, on which kind of device, whether it is in front of them, and which conversation it shows.
struct Page {
    user: Id,
    device: Device,
    visible: bool,
    viewing: Option<Id>,
}

/// A bucket of time: whose, its start (a minute's, or an hour's once folded), the conversation shown (none: none, kept
/// as `''`) and the kind of device (empty for an agent).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Bucket {
    pub user: Id,
    pub start: Timestamp,
    pub channel: Option<Id>,
    pub device: &'static str,
}

/// The pages open now, and the time credited but not yet written (`Live` holds it).
#[derive(Default)]
pub struct Screens {
    pages: HashMap<u64, Page>,
    /// When time was last credited.
    credited: Option<Timestamp>,
    pending: HashMap<Bucket, i64>,
}

impl Screens {
    /// A connection opened for `user` on a `device`: its page is in front of them until it says otherwise.
    pub fn open(&mut self, connection: u64, user: Id, device: Device) {
        self.pages.insert(connection, Page { user, device, visible: true, viewing: None });
    }

    /// A connection's device is now said to be of another kind.
    pub fn kind(&mut self, connection: u64, device: Device) {
        if let Some(page) = self.pages.get_mut(&connection) {
            page.device = device;
        }
    }

    /// A connection's page showed or hid.
    pub fn visible(&mut self, connection: u64, visible: bool) {
        if let Some(page) = self.pages.get_mut(&connection) {
            page.visible = visible;
        }
    }

    /// A connection's page now shows a conversation (one its person is in), or none.
    pub fn view(&mut self, connection: u64, channel: Option<Id>) {
        if let Some(page) = self.pages.get_mut(&connection) {
            page.viewing = channel;
        }
    }

    /// A connection closed.
    pub fn close(&mut self, connection: u64) {
        self.pages.remove(&connection);
    }

    /// Credits the time since it was last credited (`MAX_GAP` at most): to each person, split evenly between the
    /// conversations and kinds of device their visible pages show (each pair once); to each agent of `agents` (an agent
    /// and a conversation a turn of its runs in), split evenly between the conversations it works in.
    pub fn credit(&mut self, now: Timestamp, agents: &[(Id, Id)]) {
        let since = self.credited.replace(now).unwrap_or(now).max(now - MAX_GAP);
        if now <= since {
            return;
        }
        let mut shown: HashMap<Id, HashSet<(Option<Id>, &'static str)>> = HashMap::new();
        for page in self.pages.values().filter(|p| p.visible) {
            shown.entry(page.user).or_default().insert((page.viewing, page.device.as_str()));
        }
        for (agent, channel) in agents {
            shown.entry(*agent).or_default().insert((Some(*channel), ""));
        }
        for (user, places) in shown {
            let mut places: Vec<(Option<Id>, &'static str)> = places.into_iter().collect();
            places.sort_unstable_by(|a, b| (a.0.as_ref().map(Id::as_str), a.1).cmp(&(b.0.as_ref().map(Id::as_str), b.1)));
            for (minute, ms) in spread(since, now) {
                for (place, share) in places.iter().zip(shares(ms, places.len())) {
                    if share > 0 {
                        let bucket = Bucket { user, start: minute, channel: place.0, device: place.1 };
                        *self.pending.entry(bucket).or_default() += share;
                    }
                }
            }
        }
    }

    /// The time credited since last asked, to write.
    pub fn take(&mut self) -> Vec<(Bucket, i64)> {
        let mut taken: Vec<(Bucket, i64)> = self.pending.drain().collect();
        taken.sort_unstable_by(|(a, _), (b, _)| order(a).cmp(&order(b)));
        taken
    }
}

/// A bucket's place in a fixed order: by whose, its start, its conversation and its kind of device.
fn order(bucket: &Bucket) -> (&str, Timestamp, Option<&str>, &'static str) {
    (bucket.user.as_str(), bucket.start, bucket.channel.as_ref().map(Id::as_str), bucket.device)
}

/// The minutes from `start` to `end`, each with how many of its milliseconds fall between them.
fn spread(start: Timestamp, end: Timestamp) -> Vec<(Timestamp, i64)> {
    let mut minutes = Vec::new();
    let mut at = start;
    while at < end {
        let minute = at - at.rem_euclid(MINUTE);
        let until = (minute + MINUTE).min(end);
        minutes.push((minute, until - at));
        at = until;
    }
    minutes
}

/// `total` split into `parts` whole shares as even as can be, adding up to it.
fn shares(total: i64, parts: usize) -> Vec<i64> {
    let n = i64::try_from(parts).unwrap_or(i64::MAX).max(1);
    (0..n).map(|i| total * (i + 1) / n - total * i / n).collect()
}

/// The agents at work, each with a conversation a turn of its runs in: a piece of work not waiting its turn, in a live
/// session only while a turn runs there (or a message waits for one); in this workspace (`here`) alone.
fn agents_at_work(here: &crate::workspaces::Here) -> Vec<(Id, Id)> {
    let turns: HashMap<Id, bool> = crate::resident::activity().into_iter().map(|(agent, turn, _, _)| (agent, turn)).collect();
    let mut working: Vec<(Id, Id)> = crate::jobs::snapshot_in(here.id)
        .into_iter()
        .filter(|job| !job.waiting && turns.get(&job.user_id).copied().unwrap_or(true))
        .map(|job| (job.user_id, job.channel_id))
        .collect();
    working.sort_unstable_by(|a, b| crate::ids::fixed_order(&a.0, &b.0).then_with(|| crate::ids::fixed_order(&a.1, &b.1)));
    working.dedup();
    working
}

/// Adds the time of each bucket to what is stored.
pub async fn store(db: &Db, buckets: &[(Bucket, i64)]) {
    if buckets.is_empty() {
        return;
    }
    let conn = db.conn().await;
    for (bucket, ms) in buckets {
        let key = (bucket.user, bucket.start, crate::db::key_of(bucket.channel), bucket.device);
        let added = conn
            .execute(
                "UPDATE connected_time SET ms = ms + ?5 WHERE user_id = ?1 AND start = ?2 AND channel_id = ?3 AND device = ?4",
                (key.0, key.1, key.2.clone(), key.3, *ms),
            )
            .await;
        let stored = match added {
            Ok(0) => conn
                .execute(
                    "INSERT INTO connected_time (user_id, start, channel_id, device, ms) VALUES (?1, ?2, ?3, ?4, ?5)",
                    (key.0, key.1, key.2, key.3, *ms),
                )
                .await
                .map(|_| ()),
            Ok(_) => Ok(()),
            Err(e) => Err(e),
        };
        if let Err(e) = stored {
            tracing::warn!("Could not store the time connected of user {}: {e}", bucket.user);
        }
    }
}

/// Folds the minutes older than 30 days into their hours, and forgets what is older than 400 days.
pub async fn fold(db: &Db, now: Timestamp) -> crate::error::ApiResult<()> {
    let cutoff = now - MINUTES_KEPT;
    let mut hours: HashMap<(Id, Timestamp, String, String), i64> = HashMap::new();
    {
        let conn = db.conn().await;
        let mut rows = conn
            .query(
                "SELECT user_id, start, channel_id, device, ms FROM connected_time WHERE start < ?1 AND start % ?2 <> 0",
                (cutoff, HOUR),
            )
            .await?;
        while let Some(row) = rows.next().await? {
            let start: Timestamp = row.get(1)?;
            let key = (row.id(0)?, start - start.rem_euclid(HOUR), row.get(2)?, row.get(3)?);
            *hours.entry(key).or_default() += row.get::<i64>(4)?;
        }
    }
    let conn = db.conn().await;
    conn.execute("BEGIN", ()).await?;
    let folded = async {
        for ((user, hour, channel, device), ms) in &hours {
            let key = (*user, *hour, channel.as_str(), device.as_str(), *ms);
            let changed = conn
                .execute(
                    "UPDATE connected_time SET ms = ms + ?5
                     WHERE user_id = ?1 AND start = ?2 AND channel_id = ?3 AND device = ?4",
                    key,
                )
                .await?;
            if changed == 0 {
                conn.execute(
                    "INSERT INTO connected_time (user_id, start, channel_id, device, ms) VALUES (?1, ?2, ?3, ?4, ?5)",
                    key,
                )
                .await?;
            }
        }
        conn.execute("DELETE FROM connected_time WHERE start < ?1 AND start % ?2 <> 0", (cutoff, HOUR)).await?;
        conn.execute("DELETE FROM connected_time WHERE start < ?1", [now - KEPT]).await?;
        Ok::<(), turso::Error>(())
    }
    .await;
    match folded {
        Ok(()) => {
            conn.execute("COMMIT", ()).await?;
            Ok(())
        }
        Err(e) => {
            let _ = conn.execute("ROLLBACK", ()).await;
            Err(e.into())
        }
    }
}

/// A party's time connected from `from` to `to` (excluded): each bucket's start, conversation, kind of device and
/// milliseconds.
pub async fn read(
    db: &Db,
    user: Id,
    from: Timestamp,
    to: Timestamp,
) -> crate::error::ApiResult<Vec<(Timestamp, Option<Id>, String, i64)>> {
    let conn = db.conn().await;
    let mut rows = conn
        .query(
            "SELECT start, channel_id, device, ms FROM connected_time
             WHERE user_id = ?1 AND start >= ?2 AND start < ?3 ORDER BY start",
            (user, from, to),
        )
        .await?;
    let mut buckets = Vec::new();
    while let Some(row) = rows.next().await? {
        buckets.push((row.get(0)?, row.id_if_any(1)?, row.get(2)?, row.get(3)?));
    }
    Ok(buckets)
}

/// When a party's earliest time kept falls, in each conversation (or none).
pub async fn firsts(db: &Db, user: Id) -> crate::error::ApiResult<Vec<(Option<Id>, Timestamp)>> {
    let conn = db.conn().await;
    let mut rows =
        conn.query("SELECT channel_id, MIN(start) FROM connected_time WHERE user_id = ?1 GROUP BY channel_id", [user]).await?;
    let mut firsts = Vec::new();
    while let Some(row) = rows.next().await? {
        firsts.push((row.id_if_any(0)?, row.get(1)?));
    }
    Ok(firsts)
}

/// When the server began to record time connected, if it has.
pub async fn since(db: &Db) -> Option<Timestamp> {
    crate::db::setting(db, SINCE).await.ok().flatten().and_then(|at| at.parse().ok())
}

/// Starts recording: notes when it began (the first time), then every few seconds credits the time of the pages open
/// and the agents at work, writes it every half a minute, and folds what is old every day (and once at the start).
pub async fn start(state: &AppState) {
    if since(&state.db).await.is_none()
        && let Err(e) = crate::db::set_setting(&state.db, SINCE, Some(&crate::db::now().to_string())).await
    {
        tracing::warn!("Could not note when time connected began to be recorded: {e}");
    }
    let state = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut ticks: u64 = 0;
        let mut folded_at: Option<Timestamp> = None;
        loop {
            tick.tick().await;
            ticks += 1;
            let now = crate::db::now();
            let agents = agents_at_work(&state.workspace);
            state.live.screens(|screens| screens.credit(now, &agents));
            if ticks.is_multiple_of(TICKS_PER_WRITE) {
                let taken = state.live.screens(Screens::take);
                store(&state.db, &taken).await;
            }
            if folded_at.is_none_or(|at| now - at >= DAY) {
                folded_at = Some(now);
                if let Err(e) = fold(&state.db, now).await {
                    tracing::warn!("Could not fold the old time connected: {e:?}");
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::c;

    const CY: Id = Id::constant("1whtsi9ed62m"); // u(1)
    const ADA: Id = Id::constant("8bha1d9o3190"); // u(2)
    const AGENT: Id = Id::constant("i0yofyljcuf5"); // u(3)
    /// A moment on a minute's start.
    const T: Timestamp = 1_800_000_000_000 - 1_800_000_000_000 % HOUR;

    fn totals(taken: &[(Bucket, i64)]) -> HashMap<(Id, Option<Id>, &'static str), i64> {
        let mut sums = HashMap::new();
        for (bucket, ms) in taken {
            *sums.entry((bucket.user, bucket.channel, bucket.device)).or_default() += ms;
        }
        sums
    }

    #[test]
    fn the_conversation_shown_is_told_apart_from_other_signals() {
        use polybius_protocol::{DraftSignal, ViewingSignal};
        let read = |text: &str| serde_json::from_str::<ViewingSignal>(text).ok();
        let viewing = format!(r#"{{"viewing":"{}"}}"#, c(12));
        assert_eq!(read(&viewing), Some(ViewingSignal { viewing: Some(c(12)) }));
        assert_eq!(read(r#"{"viewing":null}"#), Some(ViewingSignal { viewing: None }));
        // A draft, or what a person does, is never taken for it.
        assert_eq!(read(&format!(r#"{{"draft":{{"channel_id":"{}","body":"hi"}}}}"#, c(12))), None);
        assert_eq!(read(&format!(r#"{{"channel_id":"{}","activity":"typing","active":true}}"#, c(12))), None);
        assert!(serde_json::from_str::<DraftSignal>(&viewing).is_err());
    }

    #[test]
    fn time_is_split_into_minutes() {
        assert_eq!(spread(T + 50_000, T + 70_000), [(T, 10_000), (T + MINUTE, 10_000)]);
        assert_eq!(spread(T, T + MINUTE), [(T, MINUTE)]);
        assert!(spread(T, T).is_empty());
        assert_eq!(shares(10, 3), [3, 3, 4]);
        assert_eq!(shares(10, 3).iter().sum::<i64>(), 10);
        assert_eq!(shares(7, 1), [7]);
    }

    #[test]
    fn a_visible_page_counts_whether_or_not_it_is_used() {
        let mut screens = Screens::default();
        screens.open(1, CY, Device::Laptop);
        screens.credit(T, &[]);
        // Nothing before the first credit.
        assert!(screens.take().is_empty());
        screens.view(1, Some(c(10)));
        screens.credit(T + 5_000, &[]);
        screens.credit(T + 10_000, &[]);
        assert_eq!(totals(&screens.take()), HashMap::from([((CY, Some(c(10)), "laptop"), 10_000)]));
        // Hidden, it counts no more; shown again, it does, in no conversation.
        screens.visible(1, false);
        screens.credit(T + 15_000, &[]);
        assert!(screens.take().is_empty());
        screens.visible(1, true);
        screens.view(1, None);
        screens.credit(T + 20_000, &[]);
        assert_eq!(totals(&screens.take()), HashMap::from([((CY, None, "laptop"), 5_000)]));
        // Closed, nothing.
        screens.close(1);
        screens.credit(T + 25_000, &[]);
        assert!(screens.take().is_empty());
    }

    #[test]
    fn two_screens_at_once_never_count_twice() {
        let mut screens = Screens::default();
        screens.open(1, CY, Device::Laptop);
        screens.open(2, CY, Device::Phone);
        screens.open(3, CY, Device::Laptop);
        screens.view(1, Some(c(10)));
        screens.view(2, Some(c(11)));
        screens.view(3, Some(c(10)));
        screens.open(4, ADA, Device::Phone);
        screens.credit(T, &[]);
        screens.credit(T + 6_000, &[]);
        let sums = totals(&screens.take());
        // Cy's six seconds, half on each of the two things on his screens (two pages on the same count once).
        assert_eq!(sums[&(CY, Some(c(10)), "laptop")], 3_000);
        assert_eq!(sums[&(CY, Some(c(11)), "phone")], 3_000);
        assert_eq!(sums[&(ADA, None, "phone")], 6_000);
        assert_eq!(sums.len(), 3);
    }

    #[test]
    fn an_agent_counts_while_its_turns_run() {
        let mut screens = Screens::default();
        screens.credit(T, &[]);
        screens.credit(T + 4_000, &[(AGENT, c(10)), (AGENT, c(12))]);
        screens.credit(T + 8_000, &[]);
        let sums = totals(&screens.take());
        assert_eq!(sums, HashMap::from([((AGENT, Some(c(10)), ""), 2_000), ((AGENT, Some(c(12)), ""), 2_000)]));
    }

    #[test]
    fn a_stall_credits_little() {
        let mut screens = Screens::default();
        screens.open(1, CY, Device::Laptop);
        screens.credit(T, &[]);
        screens.credit(T + 10 * MINUTE, &[]);
        assert_eq!(totals(&screens.take())[&(CY, None, "laptop")], MAX_GAP);
        // A clock going back credits nothing.
        screens.credit(T, &[]);
        assert!(screens.take().is_empty());
    }

    /// Buckets as `read` gives them, in a fixed order: by their start, their conversation, their device, their time.
    fn in_order(mut buckets: Vec<(Timestamp, Option<Id>, String, i64)>) -> Vec<(Timestamp, Option<Id>, String, i64)> {
        let key = |b: &(Timestamp, Option<Id>, String, i64)| (b.0, b.1.map(|c| c.to_string()), b.2.clone(), b.3);
        buckets.sort_by_key(key);
        buckets
    }

    async fn workspace(name: &str) -> (Db, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("polybius-connected-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(dir.join("workspace.db").to_str().unwrap()).await.unwrap();
        (db, dir)
    }

    #[tokio::test]
    async fn buckets_add_up_and_fold_into_hours() {
        let (db, dir) = workspace("fold").await;
        let now = T + 40 * DAY;
        let old = T + 3 * HOUR; // more than 30 days before now
        let bucket = |start, channel| Bucket { user: CY, start, channel, device: "laptop" };
        store(&db, &[(bucket(old + MINUTE, Some(c(10))), 20_000), (bucket(old + 2 * MINUTE, Some(c(10))), 30_000)]).await;
        store(&db, &[(bucket(old + 2 * MINUTE, Some(c(10))), 10_000), (bucket(old, Some(c(10))), 5_000)]).await;
        store(&db, &[(bucket(old + 5 * MINUTE, Some(c(11))), 1_000), (bucket(now - MINUTE, Some(c(10))), 60_000)]).await;
        // Something older than 400 days.
        store(&db, &[(bucket(now - KEPT - HOUR, Some(c(10))), 9_000)]).await;
        assert_eq!(read(&db, CY, old, i64::MAX).await.unwrap().len(), 5);

        fold(&db, now).await.unwrap();
        let kept = in_order(read(&db, CY, 0, i64::MAX).await.unwrap());
        // The old minutes of each conversation are now their hour (the hour's own first minute included), the recent
        // ones stay minutes, and the oldest are gone.
        assert_eq!(
            kept,
            in_order(vec![
                (old, Some(c(10)), "laptop".to_owned(), 65_000),
                (old, Some(c(11)), "laptop".to_owned(), 1_000),
                (now - MINUTE, Some(c(10)), "laptop".to_owned(), 60_000)
            ])
        );
        // Folding again changes nothing.
        fold(&db, now).await.unwrap();
        let again = in_order(read(&db, CY, 0, i64::MAX).await.unwrap());
        assert_eq!(again, kept);
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
