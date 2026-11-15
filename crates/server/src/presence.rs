//! Who is here, and what they are doing. Each open live connection says whether its person uses it, so a person is
//! online while some device of theirs was used in the last five minutes, away while Polybius is open but untouched,
//! and offline once no connection of theirs is left (when they were last here is kept, in the database too). Each
//! connection also says whether it is on a phone or a computer, so everyone sees which kinds of device a person is on:
//! while they are online, those used in the last five minutes; while they are away, those open. What a person does in
//! a conversation (typing, recording, attaching a file) is told to its members as it starts and stops; the client
//! renews it every few seconds, and it lapses on its own otherwise (typing is read from their drafts, `drafts.rs`, and
//! lapses four seconds after the last change). An agent is thinking while a turn of its runs anywhere, and its
//! background tasks are counted. Everyone sees each party's status, never where they are.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use polybius_protocol::{Device, Devices, Id, PartyStatus, PlaceActivity, Presence, Timestamp};

use crate::{AppState, db::Db};

/// How long a person may leave Polybius untouched before they show as away.
pub const AWAY_AFTER: i64 = 5 * 60 * 1000;
/// How long something a person does lasts without being renewed (their client renews it every three seconds).
pub const ACTIVITY_LASTS: i64 = 8 * 1000;

/// An open connection: whose, on which kind of device, whether its page is in front of them, and when they last used it.
struct Connection {
    user: Id,
    device: Device,
    visible: bool,
    used_at: Timestamp,
}

/// Something a person is doing: until when it lasts, and who hears of it (the conversation's members when it began).
struct Doing {
    until: Timestamp,
    audience: Arc<[Id]>,
}

/// What changed, for the server to tell (and to store).
#[derive(Debug, Default, PartialEq)]
pub struct Changes {
    /// The parties whose status changed, as it is now (for everyone).
    pub statuses: Vec<PartyStatus>,
    /// What began (`true`) or ended in a conversation, and who hears of it.
    pub activities: Vec<(PlaceActivity, bool, Arc<[Id]>)>,
    /// The people who just left (no connection of theirs is open), and when they were last here.
    pub left: Vec<(Id, Timestamp)>,
}

impl Changes {
    /// Adds what else changed.
    pub fn extend(&mut self, other: Changes) {
        self.statuses.extend(other.statuses);
        self.activities.extend(other.activities);
        self.left.extend(other.left);
    }
}

/// What an agent is doing: whether a turn of its runs, whether a tool use of its own is under way in one, and how many
/// background tasks (its subagents among them) run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AtWork {
    pub thinking: bool,
    pub tools: bool,
    pub tasks: u32,
}

/// Who is here and what they are doing, kept in memory (`Live` holds it).
#[derive(Default)]
pub struct Tracker {
    connections: HashMap<u64, Connection>,
    /// When each person was last here, as known when they left (or from the database, at the start).
    last_seen: HashMap<Id, Timestamp>,
    /// When each person connected now last used Polybius.
    used: HashMap<Id, Timestamp>,
    doing: HashMap<PlaceActivity, Doing>,
    /// The agents at work.
    agents: HashMap<Id, AtWork>,
    /// The status each party was last told with.
    told: HashMap<Id, PartyStatus>,
}

impl Tracker {
    /// Takes in when people were last here, as stored.
    pub fn remember(&mut self, seen: impl IntoIterator<Item = (Id, Timestamp)>) {
        for (user, at) in seen {
            let known = self.last_seen.entry(user).or_insert(at);
            *known = (*known).max(at);
        }
    }

    /// A connection opened for `user` on a `device`, its page in front of them.
    pub fn connect(&mut self, connection: u64, user: Id, device: Device, now: Timestamp) -> Changes {
        self.connections.insert(connection, Connection { user, device, visible: true, used_at: now });
        self.note_use(user, now);
        self.changes(now, Vec::new(), Vec::new())
    }

    /// A connection's page showed (which counts as using it) or hid.
    pub fn visible(&mut self, connection: u64, visible: bool, now: Timestamp) -> Changes {
        let Some(open) = self.connections.get_mut(&connection) else { return Changes::default() };
        open.visible = visible;
        if visible {
            return self.used(connection, now);
        }
        Changes::default()
    }

    /// Its person used a connection (typed, clicked, scrolled).
    pub fn used(&mut self, connection: u64, now: Timestamp) -> Changes {
        let Some(open) = self.connections.get_mut(&connection) else { return Changes::default() };
        open.used_at = open.used_at.max(now);
        let user = open.user;
        self.note_use(user, now);
        self.changes(now, Vec::new(), Vec::new())
    }

    fn note_use(&mut self, user: Id, now: Timestamp) {
        let used = self.used.entry(user).or_insert(now);
        *used = (*used).max(now);
    }

    /// A connection closed. Its person's last one, and they have left: what they were doing ends.
    pub fn disconnect(&mut self, connection: u64, now: Timestamp) -> Changes {
        let Some(closed) = self.connections.remove(&connection) else { return Changes::default() };
        let user = closed.user;
        if self.connections.values().any(|c| c.user == user) {
            return self.changes(now, Vec::new(), Vec::new());
        }
        let at = self.used.remove(&user).unwrap_or(closed.used_at).max(closed.used_at);
        self.remember([(user, at)]);
        let ended: Vec<PlaceActivity> = self.doing.keys().filter(|a| a.user_id == user).copied().collect();
        let mut activities = Vec::new();
        for activity in ended {
            if let Some(doing) = self.doing.remove(&activity) {
                activities.push((activity, false, doing.audience));
            }
        }
        self.changes(now, activities, vec![(user, at)])
    }

    /// Someone began or renewed (`active`), or ended, something in a conversation; `audience` is who hears of it if it
    /// begins.
    pub fn activity(&mut self, activity: PlaceActivity, active: bool, audience: Arc<[Id]>, now: Timestamp) -> Changes {
        self.activity_for(activity, active, audience, now, ACTIVITY_LASTS)
    }

    /// The same, for something that lasts `lasts` milliseconds unless renewed (typing, read from a draft's changes).
    pub fn activity_for(
        &mut self,
        activity: PlaceActivity,
        active: bool,
        audience: Arc<[Id]>,
        now: Timestamp,
        lasts: i64,
    ) -> Changes {
        let mut activities = Vec::new();
        if active {
            match self.doing.get_mut(&activity) {
                Some(doing) => doing.until = now + lasts,
                None => {
                    activities.push((activity, true, audience.clone()));
                    self.doing.insert(activity, Doing { until: now + lasts, audience });
                }
            }
        } else if let Some(doing) = self.doing.remove(&activity) {
            activities.push((activity, false, doing.audience));
        }
        self.changes(now, activities, Vec::new())
    }

    /// What each agent at work is doing now: whether a turn of its runs, and how many background tasks (an agent left out
    /// is idle).
    pub fn agents(&mut self, at_work: HashMap<Id, AtWork>, now: Timestamp) -> Changes {
        self.agents = at_work.into_iter().filter(|(_, work)| work.thinking || work.tasks > 0).collect();
        self.changes(now, Vec::new(), Vec::new())
    }

    /// What time alone changes: what was not renewed ends, and who left Polybius untouched for a while is away.
    pub fn sweep(&mut self, now: Timestamp) -> Changes {
        let lapsed: Vec<PlaceActivity> = self.doing.iter().filter(|(_, d)| d.until <= now).map(|(a, _)| *a).collect();
        let mut activities = Vec::new();
        for activity in lapsed {
            if let Some(doing) = self.doing.remove(&activity) {
                activities.push((activity, false, doing.audience));
            }
        }
        self.changes(now, activities, Vec::new())
    }

    /// A party's status now.
    pub fn status(&self, user: Id, now: Timestamp) -> PartyStatus {
        let used_at = self.connections.values().filter(|c| c.user == user).map(|c| c.used_at).max();
        let presence = match used_at {
            None => Presence::Offline,
            Some(at) if now - at < AWAY_AFTER => Presence::Online,
            Some(_) => Presence::Away,
        };
        // Online, the devices used lately; away, those open (offline, there are none).
        let mut devices = Devices::default();
        for open in self.connections.values().filter(|c| c.user == user) {
            if presence == Presence::Away || now - open.used_at < AWAY_AFTER {
                devices.add(open.device);
            }
        }
        // (Recording shows before attaching, attaching before typing.)
        let activity = self.doing.keys().filter(|a| a.user_id == user).map(|a| a.activity).max();
        let work = self.agents.get(&user).copied().unwrap_or_default();
        PartyStatus {
            user_id: user,
            presence,
            last_seen: self.last_seen.get(&user).copied(),
            activity,
            thinking: work.thinking,
            tools: work.thinking && work.tools,
            subagents: work.tasks,
            devices,
        }
    }

    /// What is going on in the conversations `user` hears of.
    pub fn activities_for(&self, user: Id) -> Vec<PlaceActivity> {
        let mut list: Vec<PlaceActivity> =
            self.doing.iter().filter(|(_, d)| d.audience.contains(&user)).map(|(a, _)| *a).collect();
        list.sort_by_key(|a| (a.channel_id, a.thread_root, a.user_id, a.activity));
        list
    }

    /// The people with Polybius open and in front of them on some device.
    pub fn present(&self) -> HashSet<Id> {
        self.connections.values().filter(|c| c.visible).map(|c| c.user).collect()
    }

    /// When each person connected now last used Polybius.
    pub fn in_use(&self) -> Vec<(Id, Timestamp)> {
        self.used.iter().map(|(user, at)| (*user, *at)).collect()
    }

    /// The statuses that changed since they were last told, with what else changed.
    fn changes(
        &mut self,
        now: Timestamp,
        activities: Vec<(PlaceActivity, bool, Arc<[Id]>)>,
        left: Vec<(Id, Timestamp)>,
    ) -> Changes {
        let mut users: HashSet<Id> = self.told.keys().copied().collect();
        users.extend(self.connections.values().map(|c| c.user));
        users.extend(self.doing.keys().map(|a| a.user_id));
        users.extend(self.agents.keys().copied());
        let mut users: Vec<Id> = users.into_iter().collect();
        users.sort_unstable();
        let mut statuses = Vec::new();
        for user in users {
            let status = self.status(user, now);
            if self.told.get(&user) != Some(&status) {
                self.told.insert(user, status.clone());
                statuses.push(status);
            }
        }
        Changes { statuses, activities, left }
    }
}

/// What each agent at work is doing now, from the pieces of work under way and the live sessions: a turn runs where a
/// piece of work is not waiting its turn (and, in a live session, a turn has begun or a message waits for one), a tool
/// use of its own is under way in such a turn, and the live sessions' background tasks are counted.
fn agents_at_work() -> HashMap<Id, AtWork> {
    let sessions: HashMap<crate::jobs::Place, (bool, bool, usize)> =
        crate::resident::activity().into_iter().map(|(place, turn, tools, tasks)| (place, (turn, tools, tasks))).collect();
    let using_tools: HashSet<crate::jobs::Place> = crate::jobs::using_tools().into_iter().collect();
    // Each place once: its agent, and whether a piece of work of its there is not waiting.
    let mut places: HashMap<crate::jobs::Place, (Id, bool)> = HashMap::new();
    for job in crate::jobs::snapshot() {
        let place = places.entry((job.channel_id, job.thread_root)).or_insert((job.user_id, false));
        place.1 |= !job.waiting;
    }
    let mut agents: HashMap<Id, AtWork> = HashMap::new();
    for (place, (agent, working)) in places {
        let entry = agents.entry(agent).or_default();
        match sessions.get(&place) {
            Some((turn, tools, tasks)) => {
                entry.thinking |= working && *turn;
                entry.tools |= working && *tools;
                entry.tasks += u32::try_from(*tasks).unwrap_or(u32::MAX);
            }
            None => {
                entry.thinking |= working;
                entry.tools |= working && using_tools.contains(&place);
            }
        }
    }
    agents
}

/// When people were last here, as stored.
async fn stored(db: &Db) -> Vec<(Id, Timestamp)> {
    let conn = db.conn().await;
    let Ok(mut rows) = conn.query("SELECT id, last_seen FROM users WHERE last_seen IS NOT NULL", ()).await else {
        return Vec::new();
    };
    let mut seen = Vec::new();
    while let Ok(Some(row)) = rows.next().await {
        if let (Ok(id), Ok(at)) = (row.get::<Id>(0), row.get::<Timestamp>(1)) {
            seen.push((id, at));
        }
    }
    seen
}

/// Stores when people were last here (never earlier than what is stored).
pub async fn store(db: &Db, seen: &[(Id, Timestamp)]) {
    if seen.is_empty() {
        return;
    }
    let conn = db.conn().await;
    for (user, at) in seen {
        let stored = conn
            .execute("UPDATE users SET last_seen = ?1 WHERE id = ?2 AND (last_seen IS NULL OR last_seen < ?1)", (*at, *user))
            .await;
        if let Err(e) = stored {
            tracing::warn!("Could not store when user {user} was last here: {e}");
        }
    }
}

/// Tells what changed, and stores when those who left were last here.
pub async fn tell(state: &AppState, changes: Changes) {
    state.live.tell(&changes);
    store(&state.db, &changes.left).await;
}

/// Starts following who is here: when people were last here is read from the database first, then every second what
/// lapsed ends, who is idle shows as away and the agents' work is followed, and every minute when the people connected
/// were last here is stored (so a server that stops without closing its connections keeps it).
pub async fn start(state: &AppState) {
    let seen = stored(&state.db).await;
    state.live.track(|tracker| tracker.remember(seen));
    let state = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut written: HashMap<Id, Timestamp> = HashMap::new();
        let mut ticks: u64 = 0;
        loop {
            tick.tick().await;
            ticks += 1;
            let now = crate::db::now();
            let at_work = agents_at_work();
            let changes = state.live.track(|tracker| {
                let mut changes = tracker.sweep(now);
                changes.extend(tracker.agents(at_work, now));
                changes
            });
            tell(&state, changes).await;
            if ticks.is_multiple_of(60) {
                let fresh: Vec<(Id, Timestamp)> = state
                    .live
                    .track(|tracker| tracker.in_use())
                    .into_iter()
                    .filter(|(user, at)| written.get(user) != Some(at))
                    .collect();
                store(&state.db, &fresh).await;
                written.extend(fresh);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use polybius_protocol::Activity;

    const AMON: Id = 1;
    const ADA: Id = 2;
    const AGENT: Id = 3;

    fn typing(user: Id, channel_id: Id) -> PlaceActivity {
        PlaceActivity { channel_id, thread_root: None, user_id: user, activity: Activity::Typing }
    }

    fn members() -> Arc<[Id]> {
        Arc::from(vec![AMON, ADA])
    }

    #[test]
    fn online_away_and_offline() {
        let mut tracker = Tracker::default();
        assert_eq!(tracker.status(AMON, 0).presence, Presence::Offline);

        // Connecting puts them online, and says so once.
        let changes = tracker.connect(1, AMON, Device::Computer, 1_000);
        assert_eq!(changes.statuses.len(), 1);
        assert_eq!(changes.statuses[0].presence, Presence::Online);
        assert!(tracker.sweep(2_000).statuses.is_empty());

        // Untouched for five minutes, they are away; using it again, online.
        assert!(tracker.sweep(1_000 + AWAY_AFTER - 1).statuses.is_empty());
        let away = tracker.sweep(1_000 + AWAY_AFTER);
        assert_eq!(away.statuses[0].presence, Presence::Away);
        let back = tracker.used(1, 1_000 + AWAY_AFTER + 10);
        assert_eq!(back.statuses[0].presence, Presence::Online);
        // A page shown again counts as using it; hiding it does not.
        assert!(tracker.visible(1, false, 400_000).statuses.is_empty());
        assert_eq!(tracker.sweep(1_000 + 2 * AWAY_AFTER + 10).statuses[0].presence, Presence::Away);
        assert_eq!(tracker.visible(1, true, 700_000).statuses[0].presence, Presence::Online);
    }

    fn on(phone: bool, computer: bool) -> Devices {
        Devices { phone, computer }
    }

    #[test]
    fn which_devices_they_are_on() {
        let mut tracker = Tracker::default();
        // Offline: none.
        assert_eq!(tracker.status(AMON, 0).devices, on(false, false));

        // A phone only, then a computer too: each said as it changes.
        assert_eq!(tracker.connect(1, AMON, Device::Phone, 1_000).statuses[0].devices, on(true, false));
        assert_eq!(tracker.connect(2, AMON, Device::Computer, 2_000).statuses[0].devices, on(true, true));
        // A second phone changes nothing.
        assert!(tracker.connect(3, AMON, Device::Phone, 3_000).statuses.is_empty());

        // The phones left untouched while the computer is used: once they are idle, only the computer counts.
        tracker.used(2, 60_000);
        assert!(tracker.sweep(3_000 + AWAY_AFTER - 1).statuses.is_empty());
        let idle = tracker.sweep(3_000 + AWAY_AFTER);
        assert_eq!(idle.statuses.len(), 1);
        assert_eq!(idle.statuses[0].presence, Presence::Online);
        assert_eq!(idle.statuses[0].devices, on(false, true));
        // A phone used again counts again.
        assert_eq!(tracker.used(1, 3_000 + AWAY_AFTER + 1).statuses[0].devices, on(true, true));

        // Away (all of them untouched for a while): every device open counts.
        let away = tracker.sweep(3_000 + 2 * AWAY_AFTER + 1);
        assert_eq!(away.statuses[0].presence, Presence::Away);
        assert_eq!(away.statuses[0].devices, on(true, true));

        // Both in use again: the computer closing leaves the phone, the idle phone closing changes nothing, and the last
        // one closing leaves none.
        tracker.used(1, 700_000);
        tracker.used(2, 700_000);
        assert_eq!(tracker.disconnect(2, 700_001).statuses[0].devices, on(true, false));
        assert!(tracker.disconnect(3, 700_002).statuses.is_empty());
        let gone = tracker.disconnect(1, 700_003);
        assert_eq!(gone.statuses[0].presence, Presence::Offline);
        assert_eq!(gone.statuses[0].devices, on(false, false));
    }

    #[test]
    fn a_computer_only_and_an_agent_on_none() {
        let mut tracker = Tracker::default();
        assert_eq!(tracker.connect(1, ADA, Device::Computer, 0).statuses[0].devices, on(false, true));
        // Closing it, offline: none.
        assert_eq!(tracker.disconnect(1, 1).statuses[0].devices, on(false, false));
        // An agent at work is on no device.
        let changes = tracker.agents(HashMap::from([(AGENT, AtWork { thinking: true, tools: false, tasks: 0 })]), 2);
        assert_eq!(changes.statuses[0].devices, on(false, false));
    }

    #[test]
    fn a_client_names_its_device() {
        assert_eq!(Device::named(Some("phone")), Device::Phone);
        assert_eq!(Device::named(Some("computer")), Device::Computer);
        // An older client says nothing, another something unknown: a computer.
        assert_eq!(Device::named(None), Device::Computer);
        assert_eq!(Device::named(Some("tablet")), Device::Computer);
        // A status from an older server, without devices, reads as on none.
        let old: PartyStatus = serde_json::from_str(r#"{"user_id":1,"presence":"online"}"#).unwrap();
        assert_eq!(old.devices, on(false, false));
    }

    #[test]
    fn the_last_connection_leaving_is_when_they_were_last_seen() {
        let mut tracker = Tracker::default();
        tracker.remember([(AMON, 500)]);
        assert_eq!(tracker.status(AMON, 600).last_seen, Some(500));
        tracker.connect(1, AMON, Device::Computer, 1_000);
        tracker.connect(2, AMON, Device::Computer, 2_000);
        tracker.used(2, 3_000);
        // One device closing: still online, and nothing to store.
        let one = tracker.disconnect(2, 4_000);
        assert!(one.statuses.is_empty());
        assert!(one.left.is_empty());
        assert_eq!(tracker.status(AMON, 4_000).presence, Presence::Online);
        // The last one: offline, last seen when they last used Polybius on any device.
        let gone = tracker.disconnect(1, 9_000);
        assert_eq!(gone.left, vec![(AMON, 3_000)]);
        assert_eq!(gone.statuses[0].presence, Presence::Offline);
        assert_eq!(gone.statuses[0].last_seen, Some(3_000));
        // Never earlier than what was known.
        tracker.remember([(AMON, 2_000)]);
        assert_eq!(tracker.status(AMON, 10_000).last_seen, Some(3_000));
        // Closing a connection twice changes nothing.
        assert_eq!(tracker.disconnect(1, 11_000), Changes::default());
    }

    #[test]
    fn typing_lapses_unless_renewed() {
        let mut tracker = Tracker::default();
        tracker.connect(1, AMON, Device::Computer, 0);
        let began = tracker.activity(typing(AMON, 7), true, members(), 1_000);
        assert_eq!(began.activities.len(), 1);
        assert!(began.activities[0].1);
        assert_eq!(&*began.activities[0].2, &[AMON, ADA]);
        assert_eq!(began.statuses[0].activity, Some(Activity::Typing));
        assert_eq!(tracker.activities_for(ADA), vec![typing(AMON, 7)]);
        assert!(tracker.activities_for(AGENT).is_empty());

        // Renewed, it says nothing new and lasts on.
        assert_eq!(tracker.activity(typing(AMON, 7), true, members(), 6_000), Changes::default());
        assert_eq!(tracker.sweep(1_000 + ACTIVITY_LASTS), Changes::default());
        // Not renewed, it lapses: its members hear it ended, and everyone that it did.
        let lapsed = tracker.sweep(6_000 + ACTIVITY_LASTS);
        assert_eq!(lapsed.activities.len(), 1);
        assert!(!lapsed.activities[0].1);
        assert_eq!(lapsed.statuses[0].activity, None);
        assert!(tracker.activities_for(ADA).is_empty());

        // Ended by the client, it ends at once; ending it again says nothing.
        tracker.activity(typing(AMON, 7), true, members(), 20_000);
        let ended = tracker.activity(typing(AMON, 7), false, members(), 21_000);
        assert_eq!(ended.activities.len(), 1);
        assert_eq!(tracker.activity(typing(AMON, 7), false, members(), 22_000), Changes::default());
    }

    #[test]
    fn what_shows_first_and_what_leaving_ends() {
        let mut tracker = Tracker::default();
        tracker.connect(1, AMON, Device::Computer, 0);
        tracker.activity(typing(AMON, 7), true, members(), 1_000);
        let recording = PlaceActivity { activity: Activity::Recording, ..typing(AMON, 8) };
        let changes = tracker.activity(recording, true, members(), 1_000);
        assert_eq!(changes.statuses[0].activity, Some(Activity::Recording));
        // Leaving ends all they were doing.
        let gone = tracker.disconnect(1, 2_000);
        assert_eq!(gone.activities.len(), 2);
        assert!(gone.activities.iter().all(|(_, active, _)| !active));
        assert_eq!(gone.statuses[0].activity, None);
    }

    #[test]
    fn agents_at_work_are_told() {
        let mut tracker = Tracker::default();
        let at_work = |thinking, tools, tasks| HashMap::from([(AGENT, AtWork { thinking, tools, tasks })]);
        let changes = tracker.agents(at_work(true, false, 0), 0);
        assert!(changes.statuses[0].thinking);
        assert!(!changes.statuses[0].tools);
        assert_eq!(tracker.agents(at_work(true, false, 0), 1), Changes::default());
        // A tool use of its own is told as it begins and as it ends.
        let tools = tracker.agents(at_work(true, true, 0), 2);
        assert!(tools.statuses[0].thinking && tools.statuses[0].tools);
        let back = tracker.agents(at_work(true, false, 0), 3);
        assert!(back.statuses[0].thinking && !back.statuses[0].tools);
        // (Never a tool use outside a turn.)
        let tasks = tracker.agents(at_work(false, true, 2), 4);
        assert_eq!((tasks.statuses[0].thinking, tasks.statuses[0].tools, tasks.statuses[0].subagents), (false, false, 2));
        let idle = tracker.agents(HashMap::new(), 5);
        assert_eq!((idle.statuses[0].thinking, idle.statuses[0].subagents), (false, 0));
        assert_eq!(tracker.agents(HashMap::new(), 6), Changes::default());
    }

    #[test]
    fn present_is_who_has_it_in_front_of_them() {
        let mut tracker = Tracker::default();
        tracker.connect(1, AMON, Device::Computer, 0);
        tracker.connect(2, ADA, Device::Computer, 0);
        tracker.visible(2, false, 1);
        assert_eq!(tracker.present(), HashSet::from([AMON]));
    }

    #[tokio::test]
    async fn last_seen_is_stored() {
        let folder = std::env::temp_dir().join(format!("polybius-presence-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let db = Db::open(&folder.join("polybius.db").to_string_lossy()).await.unwrap();
        {
            let conn = db.conn().await;
            conn.execute(
                "INSERT INTO users (id, username, display_name, password_hash, created_at) VALUES (1, 'amon', 'Amon', '', 0)",
                (),
            )
            .await
            .unwrap();
        }
        assert!(stored(&db).await.is_empty());
        store(&db, &[(1, 5_000)]).await;
        store(&db, &[(1, 4_000)]).await;
        assert_eq!(stored(&db).await, vec![(1, 5_000)]);
        drop(db);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
