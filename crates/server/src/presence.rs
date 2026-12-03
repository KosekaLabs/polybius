//! Who is here, and what they are doing, by one rule for people and agents alike. A party is connected while a Polybius
//! page of theirs is open (each open live connection says whether its person uses it), or, for an agent, while a turn
//! of its runs or a subagent of its does. Connected, they are online while active in the last five minutes, then idle:
//! a person is active while using some device of theirs, an agent while its own turn runs, and anyone while doing
//! something in a conversation. While they are idle, everyone sees since when they were last active. Not connected,
//! they are offline, and everyone sees when they were last online, by the same rule: when they were last active (a
//! person's last use of Polybius before their last connection closed, an agent's last turn ending or the last thing it
//! wrote or recorded lapsing, whichever came later), kept in the database too. So an agent idle for three hours through
//! its subagents, whose last subagent then ends, was last online three hours ago, as a person idle as long who closes
//! their page. Each connection also says which of its person's devices it is on (`devices.rs`: its kind, a phone, a
//! laptop or a desktop, and its name), so everyone sees which devices a person is on: while they are online, those used
//! in the last five minutes; while they are idle, those open; each device once, however many pages it has open. What a
//! person does in a conversation (typing, recording, attaching a file) is told to its members as it starts and stops;
//! the client renews it every few seconds, and it lapses on its own otherwise (typing is read from their drafts,
//! `drafts.rs`, and lapses four seconds after the last change, an agent's as its person's: see `agent_tools::drafting`).
//! An agent is thinking while a turn of its runs anywhere, and while a tool use of its own is under way in it, everyone
//! sees which kind (reading, executing a command…: `ToolUse`); its subagents at work are counted (never its background
//! commands). Between its turns, a job of its running in the background (`agent_jobs`) keeps it online, and shows what
//! it does: building, or running. Everyone sees each party's status, never where they are. Of
//! someone writing, each one looking learns only to whom, in their own terms: to them, in their direct conversation;
//! to an agent, in a direct conversation with it; or to others (`writing_to`). Each workspace follows its own: a party
//! is here by what they do in it alone (an agent's work elsewhere included). Offline here but connected in another
//! workspace of the server, they show in another workspace (`elsewhere`), and nothing more of what they do there.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use polybius_protocol::{
    Channel, ChannelKind, Device, Id, OnDevice, PartyStatus, PlaceActivity, Presence, Timestamp, ToolUse, WritingTo,
};

use crate::{
    AppState,
    db::{Db, RowIds},
};

/// How long a party may stay connected without being active before they show as idle.
pub const IDLE_AFTER: i64 = 5 * 60 * 1000;
/// How long something a person does lasts without being renewed (their client renews it every three seconds).
pub const ACTIVITY_LASTS: i64 = 8 * 1000;

/// An open connection: whose, on which device, whether its page is in front of them, and when they last used it.
struct Connection {
    user: Id,
    on: OpenOn,
    visible: bool,
    used_at: Timestamp,
}

/// The device a connection is open on: its record among its person's devices (none for a page that named none),
/// its kind and its name, and the id its browser keeps (several browsers can be one device).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenOn {
    pub id: Option<Id>,
    pub kind: Device,
    pub name: String,
    pub key: Option<String>,
}

impl From<Device> for OpenOn {
    fn from(kind: Device) -> Self {
        Self { id: None, kind, name: String::new(), key: None }
    }
}

/// The other party of a direct conversation, and whether it is an agent (and the writer one too: agents between
/// themselves): what decides the words for someone writing there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Party {
    pub id: Id,
    pub agent: bool,
    /// Both the writer and this party are agents.
    pub agents: bool,
}

/// Where something a person does goes on, as the tracker needs it: who hears of it (the conversation's members), and
/// in a direct conversation between them and one other party, that party.
#[derive(Clone, Debug, Default)]
pub struct Audience {
    pub members: Arc<[Id]>,
    pub with: Option<Party>,
}

impl From<Arc<[Id]>> for Audience {
    fn from(members: Arc<[Id]>) -> Self {
        Self { members, with: None }
    }
}

/// In a direct conversation between `writer` and one other party, that party (whether it is an agent, and whether the
/// writer is one too); in the writer's notes to self, the writer. None in a channel, or for someone not in it.
pub async fn other_party(db: &Db, channel: &Channel, writer: Id) -> Option<Party> {
    if own_notes(channel, writer) {
        return Some(Party { id: writer, agent: false, agents: false });
    }
    let other = other_member(channel, writer)?;
    let is_agent = async |id| crate::auth::user_by_id(db, id).await.ok().flatten().map(|user| user.is_agent);
    let agent = is_agent(other).await?;
    let agents = agent && is_agent(writer).await.unwrap_or(false);
    Some(Party { id: other, agent, agents })
}

/// Whether `channel` is `writer`'s notes to self: a direct conversation with no one else in it.
fn own_notes(channel: &Channel, writer: Id) -> bool {
    channel.kind == ChannelKind::Direct && channel.members[..] == [writer]
}

/// The other member of a direct conversation between `writer` and one other party.
fn other_member(channel: &Channel, writer: Id) -> Option<Id> {
    if channel.kind != ChannelKind::Direct {
        return None;
    }
    match channel.members[..] {
        [a, b] if a == writer && b != writer => Some(b),
        [a, b] if b == writer && a != writer => Some(a),
        _ => None,
    }
}

/// Something a person is doing: until when it lasts, who hears of it (the conversation's members when it began), and
/// in a direct conversation, its other party.
struct Doing {
    until: Timestamp,
    audience: Arc<[Id]>,
    with: Option<Party>,
}

/// A party's status as the tracker keeps it: as everyone sees it, but for to whom they write, which each one looking
/// sees in their own terms (`seen_by`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// The status, without `writing_to`.
    pub shown: PartyStatus,
    /// The other party of each direct conversation they do what shows in (write, record, attach; in order, once each).
    with: Vec<Party>,
}

impl Status {
    /// The status as `viewer` sees it: while the party writes, records or attaches a file, for whom, in `viewer`'s
    /// terms, and never where.
    pub fn seen_by(&self, viewer: Id) -> PartyStatus {
        let mut status = self.shown.clone();
        if status.activity.is_some() {
            status.writing_to = Some(writing_to(&self.with, viewer, self.shown.user_id));
        }
        status
    }
}

/// For whom `writer` writes (records, attaches a file), for `viewer`, from the other party of each direct conversation
/// they do it in: the viewer, else an agent (not the viewer) or themselves (their notes: grinding too, for anyone else),
/// else, for an agent writing, another agent (huddling, `agents`), else others (a person who is not the viewer); in no
/// direct conversation, a channel. Where they do it in several places, the first of these wins.
pub fn writing_to(with: &[Party], viewer: Id, writer: Id) -> WritingTo {
    let each = with.iter().map(|party| match party {
        Party { id, .. } if *id == viewer => WritingTo::You,
        Party { agents: true, .. } => WritingTo::Agents,
        Party { agent: true, .. } => WritingTo::Agent,
        Party { id, .. } if *id == writer => WritingTo::Agent,
        Party { .. } => WritingTo::Others,
    });
    each.max().unwrap_or(WritingTo::Channel)
}

/// What changed, for the server to tell (and to store).
#[derive(Debug, Default, PartialEq)]
pub struct Changes {
    /// The parties whose status changed, as it is now (for everyone, each in their own terms).
    pub statuses: Vec<Status>,
    /// What began (`true`) or ended in a conversation, and who hears of it.
    pub activities: Vec<(PlaceActivity, bool, Arc<[Id]>)>,
    /// The parties who just left (a person's last connection closed, an agent's last turn or subagent ended), and when
    /// they were last online: when they were last active.
    pub left: Vec<(Id, Timestamp)>,
    /// Those who just came back: their first page opened while none was (for the agents told of it, `wake`).
    pub back: Vec<Back>,
}

impl Changes {
    /// Adds what else changed.
    pub fn extend(&mut self, other: Changes) {
        self.statuses.extend(other.statuses);
        self.activities.extend(other.activities);
        self.left.extend(other.left);
        self.back.extend(other.back);
    }
}

/// Someone who came back online: their first page opened (`at`) while none was open, and since when none had been
/// (`offline_since`: when their last page closed, or, if the server never saw it close, when the server started).
/// Being idle and active again is not coming back: only being offline is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Back {
    pub user: Id,
    pub at: Timestamp,
    pub offline_since: Timestamp,
}

/// What an agent is doing: whether a turn of its runs, while a tool use of its own is under way in one the kind of the
/// latest begun, how many of its subagents run (as `subagents` counts them for its limit), and while jobs of its run in
/// the background, what they do (`agent_jobs::background`: building, or running).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AtWork {
    pub thinking: bool,
    /// Every piece of work of its waits for a place among the agents at work (see `places`): shown waiting for one,
    /// never thinking.
    pub queued: bool,
    pub tool: Option<ToolUse>,
    pub tasks: u32,
    pub jobs: Option<ToolUse>,
}

/// Who is here and what they are doing, kept in memory (`Live` holds it).
#[derive(Default)]
pub struct Tracker {
    connections: HashMap<u64, Connection>,
    /// When each party was last online, as known when they left (or from the database, at the start).
    last_online: HashMap<Id, Timestamp>,
    /// When each person connected now last used Polybius.
    used: HashMap<Id, Timestamp>,
    doing: HashMap<PlaceActivity, Doing>,
    /// The agents at work: connected, through a turn of theirs or their subagents.
    agents: HashMap<Id, AtWork>,
    /// The agents seen at work since the start (whose leaving is told here, not by a connection closing).
    agent_ids: HashSet<Id>,
    /// When each agent was last active of its own: its turn running or ending, something it wrote or recorded lapsing
    /// (or, when only its subagents were seen at work, when they were first seen).
    turned: HashMap<Id, Timestamp>,
    /// The status each party was last told with.
    told: HashMap<Id, Status>,
    /// Since when each party with no page open has had none: when their last one closed (kept across restarts, see
    /// `offline_to_keep`).
    offline_since: HashMap<Id, Timestamp>,
    /// How many times `offline_since` changed, so it is stored only when it did.
    offline_changes: u64,
    /// When the server started: since then, at least, those whose last page it never saw close have had none.
    started: Option<Timestamp>,
    /// The agents set up and ready to work (see `ready_agents`): offline, they show available.
    ready: HashSet<Id>,
    /// The parties connected in another workspace of the server (see `connected`): offline here, they show elsewhere.
    elsewhere: HashSet<Id>,
}

impl Tracker {
    /// Takes in when parties were last online, as stored.
    pub fn remember(&mut self, seen: impl IntoIterator<Item = (Id, Timestamp)>) {
        for (user, at) in seen {
            let known = self.last_online.entry(user).or_insert(at);
            *known = (*known).max(at);
        }
    }

    /// The server started at `now`; `offline` is since when those whose last page closed before it had none, as stored.
    /// Anyone else had a page open when it stopped, so has had none since it started (a restart is not being away).
    pub fn begin(&mut self, now: Timestamp, offline: impl IntoIterator<Item = (Id, Timestamp)>) {
        self.started = Some(now);
        self.offline_since.extend(offline);
    }

    /// Since when each party with no page open has had none, as it is to be stored, with how many times that changed
    /// (to store it only when it did).
    pub fn offline_to_keep(&self) -> (u64, Vec<(Id, Timestamp)>) {
        let mut offline: Vec<(Id, Timestamp)> = self.offline_since.iter().map(|(u, at)| (*u, *at)).collect();
        offline.sort_by(|a, b| crate::ids::fixed_order(&a.0, &b.0));
        (self.offline_changes, offline)
    }

    /// A connection opened for `user` on a device, its page in front of them. Their first, while none was open: they
    /// are back.
    pub fn connect(&mut self, connection: u64, user: Id, on: impl Into<OpenOn>, now: Timestamp) -> Changes {
        let first = !self.connections.values().any(|c| c.user == user);
        self.connections.insert(connection, Connection { user, on: on.into(), visible: true, used_at: now });
        self.note_use(user, now);
        let mut changes = self.changes(now, Vec::new(), Vec::new());
        if first {
            let offline_since = self.offline_since.remove(&user).or(self.started).unwrap_or(now).min(now);
            self.offline_changes += 1;
            changes.back.push(Back { user, at: now, offline_since });
        }
        changes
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

    /// A device of theirs was renamed or given another kind: the connections open on it, which it returns, say so.
    pub fn relabel(&mut self, device: Id, kind: Device, name: &str, now: Timestamp) -> (Vec<u64>, Changes) {
        let mut open = Vec::new();
        for (connection, c) in &mut self.connections {
            if c.on.id == Some(device) {
                c.on.kind = kind;
                c.on.name = name.to_owned();
                open.push(*connection);
            }
        }
        open.sort_unstable();
        (open, self.changes(now, Vec::new(), Vec::new()))
    }

    /// A device of theirs became one with another (`from` merged into `to`), or one of its browsers (`key`, when given)
    /// became a device of its own (`to`): the connections open on it (of that browser only, when given), which it
    /// returns, are open on `to` now, of that kind and name.
    pub fn repoint(
        &mut self,
        from: Id,
        key: Option<&str>,
        to: Id,
        kind: Device,
        name: &str,
        now: Timestamp,
    ) -> (Vec<u64>, Changes) {
        let mut open = Vec::new();
        for (connection, c) in &mut self.connections {
            if c.on.id == Some(from) && key.is_none_or(|key| c.on.key.as_deref() == Some(key)) {
                c.on.id = Some(to);
                c.on.kind = kind;
                c.on.name = name.to_owned();
                open.push(*connection);
            }
        }
        open.sort_unstable();
        (open, self.changes(now, Vec::new(), Vec::new()))
    }

    /// Whether a device is open now, and when it was last used: online while used in the last five minutes, idle
    /// while open but untouched; none while no page is open on it.
    pub fn device(&self, device: Id, now: Timestamp) -> Option<(Presence, Timestamp)> {
        let used_at = self.connections.values().filter(|c| c.on.id == Some(device)).map(|c| c.used_at).max()?;
        let presence = if now - used_at < IDLE_AFTER { Presence::Online } else { Presence::Idle };
        Some((presence, used_at))
    }

    /// The devices open now, each with when it was last used, as it is to be kept.
    pub fn device_uses(&self) -> Vec<(Id, Timestamp)> {
        let mut uses: HashMap<Id, Timestamp> = HashMap::new();
        for c in self.connections.values() {
            if let Some(id) = c.on.id {
                let at = uses.entry(id).or_insert(c.used_at);
                *at = (*at).max(c.used_at);
            }
        }
        let mut uses: Vec<(Id, Timestamp)> = uses.into_iter().collect();
        uses.sort_by(|a, b| crate::ids::fixed_order(&a.0, &b.0));
        uses
    }

    /// The device a connection is open on, if it names one, and when its page was last used.
    pub fn connection_use(&self, connection: u64) -> Option<(Id, Timestamp)> {
        let open = self.connections.get(&connection)?;
        Some((open.on.id?, open.used_at))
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
        self.offline_since.insert(user, now);
        self.offline_changes += 1;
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
    /// begins (and the conversation's other party, if it is a direct one).
    pub fn activity(&mut self, activity: PlaceActivity, active: bool, audience: Audience, now: Timestamp) -> Changes {
        self.activity_for(activity, active, audience, now, ACTIVITY_LASTS)
    }

    /// The same, for something that lasts `lasts` milliseconds unless renewed (typing, read from a draft's changes).
    pub fn activity_for(
        &mut self,
        activity: PlaceActivity,
        active: bool,
        audience: Audience,
        now: Timestamp,
        lasts: i64,
    ) -> Changes {
        let mut activities = Vec::new();
        if active {
            match self.doing.get_mut(&activity) {
                Some(doing) => doing.until = now + lasts,
                None => {
                    let Audience { members, with } = audience;
                    activities.push((activity, true, members.clone()));
                    self.doing.insert(activity, Doing { until: now + lasts, audience: members, with });
                }
            }
        } else if let Some(doing) = self.doing.remove(&activity) {
            self.agent_active(activity.user_id, now);
            activities.push((activity, false, doing.audience));
        }
        self.changes(now, activities, Vec::new())
    }

    /// Something an agent did of its own ended now (its turn, or something it wrote or recorded): it was active until now.
    fn agent_active(&mut self, user: Id, now: Timestamp) {
        if self.agent_ids.contains(&user) {
            let at = self.turned.entry(user).or_insert(now);
            *at = (*at).max(now);
        }
    }

    /// What each agent at work is doing now: whether a turn of its runs, and how many subagents (an agent left out
    /// is at rest: not connected). Its turn running, until it ends, is when it is active; an agent first seen with only
    /// its subagents at work had a turn just before (which started them).
    pub fn agents(&mut self, at_work: HashMap<Id, AtWork>, now: Timestamp) -> Changes {
        let at_work: HashMap<Id, AtWork> =
            at_work.into_iter().filter(|(_, work)| work.thinking || work.tasks > 0 || work.jobs.is_some()).collect();
        // A turn that ran and no longer does (its agent left at work through its subagents, or not at all) ended now; so
        // did the last of its jobs that ran.
        let ended: Vec<Id> = self
            .agents
            .iter()
            .filter(|(agent, before)| {
                let now = at_work.get(agent).copied().unwrap_or_default();
                (before.thinking && !now.thinking) || (before.jobs.is_some() && now.jobs.is_none())
            })
            .map(|(agent, _)| *agent)
            .collect();
        for agent in ended {
            self.agent_active(agent, now);
        }
        for (agent, work) in &at_work {
            self.agent_ids.insert(*agent);
            if work.thinking || work.jobs.is_some() || !self.agents.contains_key(agent) {
                self.turned.insert(*agent, now);
            }
        }
        self.agents = at_work;
        self.changes(now, Vec::new(), Vec::new())
    }

    /// The agents set up and ready to work now (`ready`): those whose readiness changed are told.
    pub fn ready(&mut self, ready: HashSet<Id>, now: Timestamp) -> Changes {
        if self.ready == ready {
            return Changes::default();
        }
        self.ready = ready;
        self.changes(now, Vec::new(), Vec::new())
    }

    /// The parties connected now in the server's other workspaces (`elsewhere`): those whose status changed for it are
    /// told.
    pub fn elsewhere(&mut self, elsewhere: HashSet<Id>, now: Timestamp) -> Changes {
        if self.elsewhere == elsewhere {
            return Changes::default();
        }
        self.elsewhere = elsewhere;
        self.changes(now, Vec::new(), Vec::new())
    }

    /// What time alone changes: what was not renewed ends, and who was not active for a while is idle.
    pub fn sweep(&mut self, now: Timestamp) -> Changes {
        let lapsed: Vec<PlaceActivity> = self.doing.iter().filter(|(_, d)| d.until <= now).map(|(a, _)| *a).collect();
        let mut activities = Vec::new();
        for activity in lapsed {
            if let Some(doing) = self.doing.remove(&activity) {
                self.agent_active(activity.user_id, now);
                activities.push((activity, false, doing.audience));
            }
        }
        self.changes(now, activities, Vec::new())
    }

    /// A party's status now, as `viewer` sees it.
    pub fn status(&self, user: Id, viewer: Id, now: Timestamp) -> PartyStatus {
        self.kept(user, now).seen_by(viewer)
    }

    /// A party's status now, as kept.
    fn kept(&self, user: Id, now: Timestamp) -> Status {
        // (Recording shows before attaching, attaching before typing.)
        let activity = self.doing.keys().filter(|a| a.user_id == user).map(|a| a.activity).max();
        let work = self.agents.get(&user).copied().unwrap_or_default();
        // Connected: a page open, a turn or a subagent running, or something under way in a conversation. Active: then,
        // or within five minutes of when they last used a page or a turn of theirs last ran.
        let used_at = self.connections.values().filter(|c| c.user == user).map(|c| c.used_at).max();
        let last_active = used_at.max(self.turned.get(&user).copied());
        let connected = used_at.is_some() || work.thinking || work.tasks > 0 || work.jobs.is_some() || activity.is_some();
        let busy = work.thinking || work.jobs.is_some() || activity.is_some();
        let presence = match last_active {
            _ if !connected => Presence::Offline,
            _ if busy => Presence::Online,
            Some(at) if now - at < IDLE_AFTER => Presence::Online,
            _ => Presence::Idle,
        };
        // Online, the devices used lately; idle, those open (offline, there are none). Each device once: by its record,
        // or for pages that named none, by their kind.
        let mut on: Vec<OnDevice> = Vec::new();
        let mut counted: HashSet<(Option<Id>, Option<Device>)> = HashSet::new();
        for open in self.connections.values().filter(|c| c.user == user) {
            let which = match open.on.id {
                Some(id) => (Some(id), None),
                None => (None, Some(open.on.kind)),
            };
            if (presence == Presence::Idle || now - open.used_at < IDLE_AFTER) && counted.insert(which) {
                on.push(OnDevice { kind: open.on.kind, name: open.on.name.clone() });
            }
        }
        on.sort();
        // With whom they do what shows (write, record, attach) in direct conversations.
        let mut with: Vec<Party> = Vec::new();
        if let Some(shown) = activity {
            let writing = self.doing.iter().filter(|(a, _)| a.user_id == user && a.activity == shown);
            with = writing.filter_map(|(_, doing)| doing.with).collect();
            with.sort_by(|a, b| crate::ids::fixed_order(&a.id, &b.id).then((a.agent, a.agents).cmp(&(b.agent, b.agents))));
            with.dedup();
        }
        let shown = PartyStatus {
            user_id: user,
            presence,
            last_online: self.last_online.get(&user).copied(),
            // (Only while idle, so that being active, which changes it all the time, tells no one anything.)
            last_active: if presence == Presence::Idle { last_active } else { None },
            activity,
            writing_to: None,
            // (Waiting for a place, it is not thinking: it says so.)
            thinking: work.thinking && !work.queued,
            queued: work.queued,
            // (Between its turns, what its jobs in the background do.)
            tool: if work.queued { work.jobs } else if work.thinking { work.tool } else { work.jobs },
            subagents: work.tasks,
            on,
            ready: presence == Presence::Offline && self.ready.contains(&user),
            elsewhere: presence == Presence::Offline && self.elsewhere.contains(&user),
        };
        Status { shown, with }
    }

    /// What is going on in the conversations `user` hears of.
    pub fn activities_for(&self, user: Id) -> Vec<PlaceActivity> {
        let mut list: Vec<PlaceActivity> =
            self.doing.iter().filter(|(_, d)| d.audience.contains(&user)).map(|(a, _)| *a).collect();
        // (In a steady order: an identifier says nothing of when what it names began.)
        let key = |a: &PlaceActivity| {
            (a.channel_id.to_string(), a.thread_root.map(|t| t.to_string()), a.user_id.to_string(), a.activity)
        };
        list.sort_by_cached_key(key);
        list
    }

    /// The parties connected here now, as their status says it (not offline): a page of theirs open, an agent's turn,
    /// subagents or jobs at work, something under way in a conversation.
    pub fn connected(&self) -> HashSet<Id> {
        let pages = self.connections.values().map(|c| c.user);
        let agents = self.agents.iter().filter(|(_, w)| w.thinking || w.tasks > 0 || w.jobs.is_some()).map(|(id, _)| *id);
        let doing = self.doing.keys().map(|a| a.user_id);
        pages.chain(agents).chain(doing).collect()
    }

    /// The people with Polybius open and in front of them on some device.
    pub fn present(&self) -> HashSet<Id> {
        self.connections.values().filter(|c| c.visible).map(|c| c.user).collect()
    }

    /// When each party connected now was last online, as it is to be kept should the server stop: when they were last
    /// active (a person's last use of Polybius; an agent's now while its turn runs, else when it last did something).
    pub fn to_keep(&self, now: Timestamp) -> Vec<(Id, Timestamp)> {
        let people = self.used.iter().map(|(user, at)| (*user, *at));
        let agents = self.agents.iter().map(|(agent, work)| {
            let at = if work.thinking { now } else { self.turned.get(agent).copied().unwrap_or(now) };
            (*agent, at)
        });
        people.chain(agents).collect()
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
        users.extend(self.ready.iter().copied());
        users.extend(self.elsewhere.iter().copied());
        let mut users: Vec<Id> = users.into_iter().collect();
        users.sort_by(crate::ids::fixed_order);
        let mut statuses = Vec::new();
        let mut left = left;
        for user in users {
            let mut status = self.kept(user, now);
            // An agent no longer connected was last online when it was last active (a person's leaving is told as their
            // last page closes).
            let was_here = self.told.get(&user).is_some_and(|told| told.shown.presence != Presence::Offline);
            if status.shown.presence == Presence::Offline && was_here && self.agent_ids.contains(&user) {
                let at = self.turned.get(&user).copied().unwrap_or(now);
                self.remember([(user, at)]);
                left.push((user, at));
                status = self.kept(user, now);
            }
            if self.told.get(&user) != Some(&status) {
                self.told.insert(user, status.clone());
                statuses.push(status);
            }
        }
        Changes { statuses, activities, left, back: Vec::new() }
    }
}

/// The workspace's agents set up and ready to work: configured, signed in and able to run (as `work::unable` says).
async fn ready_agents(state: &AppState) -> HashSet<Id> {
    let mut ready = HashSet::new();
    for agent in crate::agents::all(state).await {
        let Some(config) = crate::agents::config_of(&state.db, &agent).await else { continue };
        let own = crate::agents::state_for(state, agent.id).await;
        if crate::work::unable(&own, &config).await.is_none() {
            ready.insert(agent.id);
        }
    }
    ready
}

/// What each agent at work is doing now, from the pieces of work under way and the live sessions: a turn runs where a
/// piece of work is under way (in a live session: a turn has begun or a message waits for one, a place among the
/// agents at work free or not), so an agent with a message waiting for it shows at work, never available; a tool
/// use of its own is under way in such a turn (the kind of the latest begun; at work in several places, that of the
/// first place, so it does not change from one look to the next), and its subagents at work are counted (as
/// `subagents` counts them for its limit, in live sessions and other work alike: never background commands). Only its
/// work in this workspace (`here`): what it does in another is told there alone.
fn agents_at_work(here: &crate::workspaces::Here) -> HashMap<Id, AtWork> {
    let snapshot = crate::jobs::snapshot_in(here.id);
    let jobs: Vec<(crate::jobs::Seat, bool)> = snapshot
        .iter()
        .map(|job| (crate::jobs::Seat::new((job.channel_id, job.thread_root), job.user_id), job.waiting))
        .collect();
    // (An agent's session is its own, wherever it is asked: what it does counts here when it works here.)
    let here_agents: HashSet<Id> = jobs.iter().map(|(seat, _)| seat.agent).collect();
    let activity = crate::resident::activity().into_iter().filter(|(agent, ..)| here_agents.contains(agent)).collect();
    let using_tools = crate::jobs::using_tools_in(here.id);
    let mut agents = at_work_among(activity, jobs, using_tools);
    for (agent, work) in &mut agents {
        let mut its = snapshot.iter().filter(|job| job.user_id == *agent).peekable();
        work.queued = its.peek().is_some() && its.all(|job| job.queued);
        // (Asked and waiting for a place, it is at work all the same: shown here, waiting, never available.)
        work.thinking |= work.queued;
    }
    for (agent, doing) in crate::agent_jobs::background(here.id) {
        agents.entry(agent).or_default().jobs = Some(doing);
    }
    agents
}

/// `agents_at_work`, from what each agent's live session is doing (`resident::activity`), the pieces of work under way
/// (each one's seat, and whether it waits its turn) and the tool uses of the work outside live sessions.
pub(crate) fn at_work_among(
    activity: Vec<(Id, bool, Option<ToolUse>, usize)>,
    jobs: impl IntoIterator<Item = (crate::jobs::Seat, bool)>,
    using_tools: Vec<(crate::jobs::Seat, ToolUse)>,
) -> HashMap<Id, AtWork> {
    use crate::jobs::Seat;
    type Session = (bool, Option<ToolUse>, usize);
    let sessions: HashMap<Id, Session> =
        activity.into_iter().map(|(agent, turn, tool, tasks)| (agent, (turn, tool, tasks))).collect();
    let using_tools: HashMap<Seat, ToolUse> = using_tools.into_iter().collect();
    // Each agent's seat once, in order (an agent and a place: other agents in the same place are apart), and whether a
    // piece of work of its there is not waiting.
    let mut seats: HashMap<Seat, bool> = HashMap::new();
    for (seat, waiting) in jobs {
        *seats.entry(seat).or_default() |= !waiting;
    }
    let mut seats: Vec<(Seat, bool)> = seats.into_iter().collect();
    seats.sort_by_cached_key(|(seat, _)| {
        (seat.place.0.to_string(), seat.place.1.map(|t| t.to_string()), seat.agent.to_string())
    });
    let mut agents: HashMap<Id, AtWork> = HashMap::new();
    // (Its subagents counted once, however many places it works in.)
    let mut counted: HashSet<Id> = HashSet::new();
    for (place, working) in seats {
        let entry = agents.entry(place.agent).or_default();
        let first = counted.insert(place.agent);
        match sessions.get(&place.agent) {
            Some((turn, tool, tasks)) => {
                // (A turn runs, or a message waits for one, whether its work waits for a place among the agents at work
                // or not. Never by its piece of work's waiting alone: a live session holds its work between turns while
                // its background tasks run, and a wait it once had stayed marked, showing the agent at work for good.)
                entry.thinking |= *turn;
                entry.tool = entry.tool.or(tool.filter(|_| working));
                if first {
                    entry.tasks += u32::try_from(*tasks).unwrap_or(u32::MAX);
                }
            }
            None => {
                entry.thinking = true;
                entry.tool = entry.tool.or(using_tools.get(&place).copied().filter(|_| working));
                if first {
                    entry.tasks += u32::try_from(crate::subagents::at_work_of(place.agent)).unwrap_or(u32::MAX);
                }
            }
        }
    }
    agents
}

/// The workspace's parties connected in the server's other workspaces, taken in (`Tracker::elsewhere`): only its own,
/// so that no one learns here of anyone who is not.
async fn elsewhere(state: &AppState) -> Changes {
    let others: HashSet<Id> = state
        .install()
        .all()
        .iter()
        .filter(|other| other.workspace.id != state.workspace.id)
        .flat_map(|other| other.live.track(|tracker| tracker.connected()))
        .collect();
    let mut ours = HashSet::new();
    if !others.is_empty() {
        let conn = state.db.conn().await;
        if let Ok(mut rows) = conn.query("SELECT id FROM users", ()).await {
            while let Ok(Some(row)) = rows.next().await {
                if let Ok(id) = row.id(0)
                    && others.contains(&id)
                {
                    ours.insert(id);
                }
            }
        }
    }
    state.live.track(|tracker| tracker.elsewhere(ours, crate::db::now()))
}

/// When parties were last online, as stored (in `users.last_seen`).
async fn stored(db: &Db) -> Vec<(Id, Timestamp)> {
    let conn = db.conn().await;
    let Ok(mut rows) = conn.query("SELECT id, last_seen FROM users WHERE last_seen IS NOT NULL", ()).await else {
        return Vec::new();
    };
    let mut seen = Vec::new();
    while let Ok(Some(row)) = rows.next().await {
        if let (Ok(id), Ok(at)) = (row.id(0), row.get::<Timestamp>(1)) {
            seen.push((id, at));
        }
    }
    seen
}

/// Stores when parties were last online (never earlier than what is stored).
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
            tracing::warn!("Could not store when user {user} was last online: {e}");
        }
    }
}

/// Tells what changed, stores when those who left were last online, and tells the agents who came back (`wake`).
pub async fn tell(state: &AppState, changes: Changes) {
    state.live.tell(&changes);
    store(&state.db, &changes.left).await;
    crate::wake::back(state, &changes.back);
}

/// Starts following who is here: when parties were last online, and since when those with no page open have had none,
/// are read from the database first, then every second what lapsed ends, who is no longer active shows as idle, the
/// agents' work is followed and since when those with no page open have had none is stored if it changed, and every
/// minute when the parties connected were last online is stored, with when each device open was last used (so a server
/// that stops without closing its connections, or cutting its agents' work short, keeps it).
pub async fn start(state: &AppState) {
    let seen = stored(&state.db).await;
    let offline = crate::wake::offline_stored(&state.db).await;
    state.live.track(|tracker| {
        tracker.remember(seen);
        tracker.begin(crate::db::now(), offline);
    });
    let state = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut written: HashMap<Id, Timestamp> = HashMap::new();
        let mut devices_written: HashMap<Id, Timestamp> = HashMap::new();
        let mut offline_written = state.live.track(|tracker| tracker.offline_to_keep().0);
        let mut ticks: u64 = 0;
        loop {
            tick.tick().await;
            ticks += 1;
            let now = crate::db::now();
            let at_work = agents_at_work(&state.workspace);
            let changes = state.live.track(|tracker| {
                let mut changes = tracker.sweep(now);
                changes.extend(tracker.agents(at_work, now));
                changes
            });
            tell(&state, changes).await;
            // Which of its parties are connected in the server's other workspaces (never what they do there), every few
            // seconds.
            if ticks % 5 == 1 {
                let changes = elsewhere(&state).await;
                tell(&state, changes).await;
            }
            // Which agents are set up and ready to work, at the start and every minute (an admin's sign-in, a sign-out).
            if ticks % 60 == 1 {
                let ready = ready_agents(&state).await;
                let changes = state.live.track(|tracker| tracker.ready(ready, crate::db::now()));
                tell(&state, changes).await;
            }
            // (Stored from here alone, so what is stored is always the newest.)
            let (changed, offline) = state.live.track(|tracker| tracker.offline_to_keep());
            if changed != offline_written {
                crate::wake::keep_offline(&state.db, &offline).await;
                offline_written = changed;
            }
            if ticks.is_multiple_of(60) {
                let fresh: Vec<(Id, Timestamp)> = state
                    .live
                    .track(|tracker| tracker.to_keep(now))
                    .into_iter()
                    .filter(|(user, at)| written.get(user) != Some(at))
                    .collect();
                store(&state.db, &fresh).await;
                written.extend(fresh);
                let used: Vec<(Id, Timestamp)> = state
                    .live
                    .track(|tracker| tracker.device_uses())
                    .into_iter()
                    .filter(|(device, at)| devices_written.get(device) != Some(at))
                    .collect();
                crate::devices::used(&state.accounts, &used).await;
                devices_written.extend(used);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use polybius_protocol::Activity;

    use super::*;
    use polybius_protocol::Id;
    use crate::ids::{c, u};

    const CY: Id = crate::ids::PARTY[0];
    const ADA: Id = crate::ids::PARTY[1];
    const AGENT: Id = crate::ids::PARTY[2];
    const BO: Id = crate::ids::PARTY[3];
    const ROBOT: Id = crate::ids::PARTY[4];

    fn typing(user: Id, channel_id: Id) -> PlaceActivity {
        PlaceActivity { channel_id, thread_root: None, user_id: user, activity: Activity::Typing }
    }

    fn members() -> Audience {
        Audience::from(Arc::from(vec![CY, ADA]))
    }

    #[test]
    fn someone_connected_in_another_workspace_shows_elsewhere_and_nothing_more() {
        // In the other workspace: Cy's page open, writing, and an agent at work.
        let mut there = Tracker::default();
        there.connect(1, CY, Device::Laptop, 1_000);
        writes(&mut there, CY, c(10), Some(person(ADA)), true);
        there.agents(HashMap::from([(u(40), AtWork { thinking: true, ..AtWork::default() })]), 1_000);
        let connected = there.connected();
        assert_eq!(connected, HashSet::from([CY, u(40)]));
        // Here: both show elsewhere, told once, with nothing of what they do there.
        let mut here = Tracker::default();
        let changes = here.elsewhere(connected.clone(), 2_000);
        assert_eq!(changes.statuses.len(), 2);
        for status in &changes.statuses {
            let shown = &status.shown;
            assert!(shown.elsewhere && shown.presence == Presence::Offline, "{shown:?}");
            assert!(shown.activity.is_none() && !shown.thinking && shown.tool.is_none() && shown.on.is_empty());
        }
        assert!(here.elsewhere(connected, 3_000).statuses.is_empty());
        // Cy opens a page here too: online here, no longer elsewhere.
        here.connect(2, CY, Device::Phone, 4_000);
        assert!(!here.status(CY, ADA, 4_000).elsewhere);
        assert_eq!(here.status(CY, ADA, 4_000).presence, Presence::Online);
        // Gone from the other workspace: offline.
        here.elsewhere(HashSet::new(), 5_000);
        assert!(!here.status(u(40), ADA, 5_000).elsewhere);
    }

    #[test]
    fn an_agent_ready_to_work_shows_available_while_offline() {
        let mut tracker = Tracker::default();
        let agent = u(40);
        assert!(!tracker.status(agent, ADA, 0).ready);
        // Set up and ready: available, told once.
        let changes = tracker.ready(HashSet::from([agent]), 1_000);
        assert_eq!(changes.statuses.len(), 1);
        assert!(changes.statuses[0].shown.ready && changes.statuses[0].shown.presence == Presence::Offline);
        assert!(tracker.ready(HashSet::from([agent]), 2_000).statuses.is_empty());
        // At work: online, no longer "available".
        let work = AtWork { thinking: true, ..AtWork::default() };
        let busy = tracker.agents(HashMap::from([(agent, work)]), 3_000);
        assert!(busy.statuses.iter().any(|s| s.shown.presence == Presence::Online && !s.shown.ready));
        // Signed out meanwhile, and its turn over: offline, not available.
        tracker.ready(HashSet::new(), 4_000);
        tracker.agents(HashMap::new(), 5_000);
        let status = tracker.status(agent, ADA, 5_000);
        assert!(status.presence == Presence::Offline && !status.ready);
    }

    #[test]
    fn coming_back_is_from_offline_only() {
        let mut tracker = Tracker::default();
        // The server started at 1 000, with Bo's last page closed at 500 before it (as stored).
        tracker.begin(1_000, [(BO, 500)]);
        // Cy's first page: back, offline at least since the server started (it never saw Cy's last page close).
        let came = tracker.connect(1, CY, Device::Laptop, 2_000);
        assert_eq!(came.back, [Back { user: CY, at: 2_000, offline_since: 1_000 }]);
        // A second page, being idle, then active again: not coming back.
        assert!(tracker.connect(2, CY, Device::Phone, 3_000).back.is_empty());
        assert_eq!(tracker.sweep(3_000 + IDLE_AFTER).statuses[0].shown.presence, Presence::Idle);
        let active = tracker.used(1, 4_000 + IDLE_AFTER);
        assert_eq!(active.statuses[0].shown.presence, Presence::Online);
        assert!(active.back.is_empty());
        // One page closed, then the other: offline since the last one closed; back when one opens again.
        assert!(tracker.disconnect(2, 5_000 + IDLE_AFTER).back.is_empty());
        tracker.disconnect(1, 9_000 + IDLE_AFTER);
        let (changed, offline) = tracker.offline_to_keep();
        assert_eq!(offline, [(CY, 9_000 + IDLE_AFTER), (BO, 500)]);
        let came = tracker.connect(3, CY, Device::Phone, 12_000 + IDLE_AFTER);
        assert_eq!(came.back, [Back { user: CY, at: 12_000 + IDLE_AFTER, offline_since: 9_000 + IDLE_AFTER }]);
        assert_eq!(tracker.offline_to_keep(), (changed + 1, vec![(BO, 500)]));
        // Bo, offline since before the server started, is back after all that time.
        assert_eq!(tracker.connect(4, BO, Device::Laptop, 20_000).back, [Back { user: BO, at: 20_000, offline_since: 500 }]);
        assert!(tracker.offline_to_keep().1.is_empty());
        // Without a start (in tests), a first page is back from no time at all.
        let mut fresh = Tracker::default();
        assert_eq!(fresh.connect(1, ADA, Device::Laptop, 7_000).back, [Back { user: ADA, at: 7_000, offline_since: 7_000 }]);
    }

    #[test]
    fn online_idle_and_offline() {
        let mut tracker = Tracker::default();
        assert_eq!(tracker.status(CY, ADA, 0).presence, Presence::Offline);

        // Connecting puts them online, and says so once.
        let changes = tracker.connect(1, CY, Device::Laptop, 1_000);
        assert_eq!(changes.statuses.len(), 1);
        assert_eq!(changes.statuses[0].shown.presence, Presence::Online);
        assert_eq!(changes.statuses[0].shown.last_active, None);
        assert!(tracker.sweep(2_000).statuses.is_empty());

        // Untouched for five minutes, they are idle since they last used it; using it again, online.
        assert!(tracker.sweep(1_000 + IDLE_AFTER - 1).statuses.is_empty());
        let idle = tracker.sweep(1_000 + IDLE_AFTER);
        assert_eq!(idle.statuses[0].shown.presence, Presence::Idle);
        assert_eq!(idle.statuses[0].shown.last_active, Some(1_000));
        // (Idle a while longer tells nothing new.)
        assert!(tracker.sweep(1_000 + IDLE_AFTER + 60_000).statuses.is_empty());
        let back = tracker.used(1, 1_000 + IDLE_AFTER + 61_000);
        assert_eq!(back.statuses[0].shown.presence, Presence::Online);
        assert_eq!(back.statuses[0].shown.last_active, None);
        // A page shown again counts as using it; hiding it does not.
        assert!(tracker.visible(1, false, 400_000).statuses.is_empty());
        assert_eq!(tracker.sweep(1_000 + 2 * IDLE_AFTER + 61_000).statuses[0].shown.presence, Presence::Idle);
        assert_eq!(tracker.visible(1, true, 700_000).statuses[0].shown.presence, Presence::Online);
    }

    /// The kinds of the devices a status shows, in order.
    fn kinds(status: &PartyStatus) -> Vec<Device> {
        status.on.iter().map(|d| d.kind).collect()
    }

    /// A device of a person's, by its record.
    fn device(id: Id, kind: Device, name: &str) -> OpenOn {
        OpenOn { id: Some(id), kind, name: name.to_owned(), key: None }
    }

    #[test]
    fn which_devices_they_are_on() {
        use Device::{Desktop, Laptop, Phone};
        let mut tracker = Tracker::default();
        // Offline: none.
        assert!(tracker.status(CY, ADA, 0).on.is_empty());

        // A phone only, then a laptop too: each said as it changes.
        assert_eq!(kinds(&tracker.connect(1, CY, device(u(10), Phone, "iPhone"), 1_000).statuses[0].shown), [Phone]);
        assert_eq!(kinds(&tracker.connect(2, CY, device(u(11), Laptop, "Mac"), 2_000).statuses[0].shown), [Phone, Laptop]);
        // A second page on the same phone changes nothing; a second phone counts.
        assert!(tracker.connect(3, CY, device(u(10), Phone, "iPhone"), 3_000).statuses.is_empty());
        let two = tracker.connect(4, CY, device(u(12), Phone, "Pixel"), 3_000);
        assert_eq!(kinds(&two.statuses[0].shown), [Phone, Phone, Laptop]);
        // In order of kind, then name.
        let names: Vec<&str> = two.statuses[0].shown.on.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["Pixel", "iPhone", "Mac"]);
        assert!(tracker.disconnect(4, 3_000).statuses.len() == 1);

        // The phones left untouched while the laptop is used: once they are idle, only the laptop counts.
        tracker.used(2, 60_000);
        assert!(tracker.sweep(3_000 + IDLE_AFTER - 1).statuses.is_empty());
        let idle = tracker.sweep(3_000 + IDLE_AFTER);
        assert_eq!(idle.statuses.len(), 1);
        assert_eq!(idle.statuses[0].shown.presence, Presence::Online);
        assert_eq!(kinds(&idle.statuses[0].shown), [Laptop]);
        // A phone used again counts again.
        assert_eq!(kinds(&tracker.used(1, 3_000 + IDLE_AFTER + 1).statuses[0].shown), [Phone, Laptop]);

        // Idle (all of them untouched for a while): every device open counts.
        let idle = tracker.sweep(3_000 + 2 * IDLE_AFTER + 1);
        assert_eq!(idle.statuses[0].shown.presence, Presence::Idle);
        assert_eq!(kinds(&idle.statuses[0].shown), [Phone, Laptop]);

        // The laptop said to be a desktop, renamed: its pages say so.
        let (open, changes) = tracker.relabel(u(11), Desktop, "Studio", 700_000);
        assert_eq!(open, [2]);
        assert_eq!(changes.statuses[0].shown.on[1], OnDevice { kind: Desktop, name: "Studio".into() });

        // Both in use again: the desktop closing leaves the phone, a second page of the phone closing changes nothing,
        // and the last one closing leaves none.
        tracker.used(1, 700_000);
        tracker.used(2, 700_000);
        assert_eq!(kinds(&tracker.disconnect(2, 700_001).statuses[0].shown), [Phone]);
        assert!(tracker.disconnect(3, 700_002).statuses.is_empty());
        let gone = tracker.disconnect(1, 700_003);
        assert_eq!(gone.statuses[0].shown.presence, Presence::Offline);
        assert!(gone.statuses[0].shown.on.is_empty());
    }

    #[test]
    fn devices_made_one_or_split_move_their_pages() {
        use Device::Phone;
        let mut tracker = Tracker::default();
        let on = |id: Id, key: &str| OpenOn { id: Some(id), kind: Phone, name: "iPhone".into(), key: Some(key.into()) };
        // Safari and the home-screen app, kept as two devices of one phone: two shown.
        tracker.connect(1, CY, on(u(10), "safari-key"), 1_000);
        tracker.connect(2, CY, on(u(11), "app-key"), 1_000);
        assert_eq!(tracker.status(CY, ADA, 1_000).on.len(), 2);
        // Made one: both pages are on it, one device shown.
        let (open, _) = tracker.repoint(u(11), None, u(10), Phone, "iPhone", 2_000);
        assert_eq!(open, [2]);
        assert_eq!(tracker.status(CY, ADA, 2_000).on, [OnDevice { kind: Phone, name: "iPhone".into() }]);
        assert_eq!(tracker.device(u(11), 2_000), None);
        assert_eq!(tracker.device(u(10), 2_000), Some((Presence::Online, 1_000)));
        // The app split off again, as a device named apart: only its page moves.
        let (open, _) = tracker.repoint(u(10), Some("app-key"), u(12), Phone, "iPhone app", 3_000);
        assert_eq!(open, [2]);
        assert_eq!(tracker.status(CY, ADA, 3_000).on.len(), 2);
        assert!(tracker.repoint(u(10), Some("no-such-key"), u(13), Phone, "iPhone", 3_000).0.is_empty());
    }

    #[test]
    fn each_device_open_or_not_and_when_last_used() {
        let mut tracker = Tracker::default();
        assert_eq!(tracker.device(u(10), 0), None);
        tracker.connect(1, CY, device(u(10), Device::Phone, "iPhone"), 1_000);
        tracker.connect(2, CY, device(u(10), Device::Phone, "iPhone"), 2_000);
        tracker.connect(3, CY, Device::Laptop, 2_000);
        assert_eq!(tracker.device(u(10), 3_000), Some((Presence::Online, 2_000)));
        assert_eq!(tracker.device(u(10), 2_000 + IDLE_AFTER), Some((Presence::Idle, 2_000)));
        tracker.used(1, 5_000);
        // (A page that named no device is no device of record.)
        assert_eq!(tracker.device_uses(), [(u(10), 5_000)]);
        assert_eq!(tracker.connection_use(1), Some((u(10), 5_000)));
        assert_eq!(tracker.connection_use(3), None);
        tracker.disconnect(1, 6_000);
        tracker.disconnect(2, 6_000);
        assert_eq!(tracker.device(u(10), 6_000), None);
    }

    #[test]
    fn pages_that_name_no_device_count_once_by_kind() {
        let mut tracker = Tracker::default();
        tracker.connect(1, ADA, Device::Laptop, 0);
        assert!(tracker.connect(2, ADA, Device::Laptop, 0).statuses.is_empty());
        let phone = tracker.connect(3, ADA, Device::Phone, 0);
        assert_eq!(kinds(&phone.statuses[0].shown), [Device::Phone, Device::Laptop]);
    }

    #[test]
    fn a_laptop_only_and_an_agent_on_none() {
        let mut tracker = Tracker::default();
        assert_eq!(kinds(&tracker.connect(1, ADA, Device::Laptop, 0).statuses[0].shown), [Device::Laptop]);
        // Closing it, offline: none.
        assert!(tracker.disconnect(1, 1).statuses[0].shown.on.is_empty());
        // An agent at work is on no device.
        let changes = tracker.agents(HashMap::from([(AGENT, AtWork { thinking: true, ..AtWork::default() })]), 2);
        assert!(changes.statuses[0].shown.on.is_empty());
    }

    #[test]
    fn a_client_names_its_device() {
        assert_eq!(Device::named(Some("phone")), Device::Phone);
        assert_eq!(Device::named(Some("laptop")), Device::Laptop);
        assert_eq!(Device::named(Some("desktop")), Device::Desktop);
        // A client that says nothing, or something unknown: a laptop.
        assert_eq!(Device::named(None), Device::Laptop);
        assert_eq!(Device::named(Some("tablet")), Device::Laptop);
        let new = serde_json::to_value(PartyStatus { presence: Presence::Idle, ..PartyStatus::of(CY) }).unwrap();
        assert_eq!(new["presence"], "idle");
    }

    #[test]
    fn a_person_was_last_online_when_they_last_used_it() {
        let mut tracker = Tracker::default();
        tracker.remember([(CY, 500)]);
        assert_eq!(tracker.status(CY, ADA, 600).last_online, Some(500));
        tracker.connect(1, CY, Device::Laptop, 1_000);
        tracker.connect(2, CY, Device::Laptop, 2_000);
        tracker.used(2, 3_000);
        // One device closing: still online, and nothing to store.
        let one = tracker.disconnect(2, 4_000);
        assert!(one.statuses.is_empty());
        assert!(one.left.is_empty());
        assert_eq!(tracker.status(CY, ADA, 4_000).presence, Presence::Online);
        // The last one: offline, last online when they last used Polybius on any device.
        let gone = tracker.disconnect(1, 9_000);
        assert_eq!(gone.left, vec![(CY, 3_000)]);
        assert_eq!(gone.statuses[0].shown.presence, Presence::Offline);
        assert_eq!(gone.statuses[0].shown.last_online, Some(3_000));
        // Never earlier than what was known.
        tracker.remember([(CY, 2_000)]);
        assert_eq!(tracker.status(CY, ADA, 10_000).last_online, Some(3_000));
        // Closing a connection twice changes nothing.
        assert_eq!(tracker.disconnect(1, 11_000), Changes::default());
    }

    #[test]
    fn typing_lapses_unless_renewed() {
        let mut tracker = Tracker::default();
        tracker.connect(1, CY, Device::Laptop, 0);
        let began = tracker.activity(typing(CY, c(7)), true, members(), 1_000);
        assert_eq!(began.activities.len(), 1);
        assert!(began.activities[0].1);
        assert_eq!(&*began.activities[0].2, &[CY, ADA]);
        assert_eq!(began.statuses[0].shown.activity, Some(Activity::Typing));
        assert_eq!(tracker.activities_for(ADA), vec![typing(CY, c(7))]);
        assert!(tracker.activities_for(AGENT).is_empty());

        // Renewed, it says nothing new and lasts on.
        assert_eq!(tracker.activity(typing(CY, c(7)), true, members(), 6_000), Changes::default());
        assert_eq!(tracker.sweep(1_000 + ACTIVITY_LASTS), Changes::default());
        // Not renewed, it lapses: its members hear it ended, and everyone that it did.
        let lapsed = tracker.sweep(6_000 + ACTIVITY_LASTS);
        assert_eq!(lapsed.activities.len(), 1);
        assert!(!lapsed.activities[0].1);
        assert_eq!(lapsed.statuses[0].shown.activity, None);
        assert!(tracker.activities_for(ADA).is_empty());

        // Ended by the client, it ends at once; ending it again says nothing.
        tracker.activity(typing(CY, c(7)), true, members(), 20_000);
        let ended = tracker.activity(typing(CY, c(7)), false, members(), 21_000);
        assert_eq!(ended.activities.len(), 1);
        assert_eq!(tracker.activity(typing(CY, c(7)), false, members(), 22_000), Changes::default());
    }

    #[test]
    fn what_shows_first_and_what_leaving_ends() {
        let mut tracker = Tracker::default();
        tracker.connect(1, CY, Device::Laptop, 0);
        tracker.activity(typing(CY, c(7)), true, members(), 1_000);
        let recording = PlaceActivity { activity: Activity::Recording, ..typing(CY, c(8)) };
        let changes = tracker.activity(recording, true, members(), 1_000);
        assert_eq!(changes.statuses[0].shown.activity, Some(Activity::Recording));
        // Leaving ends all they were doing.
        let gone = tracker.disconnect(1, 2_000);
        assert_eq!(gone.activities.len(), 2);
        assert!(gone.activities.iter().all(|(_, active, _)| !active));
        assert_eq!(gone.statuses[0].shown.activity, None);
    }

    #[test]
    fn agents_at_work_are_told() {
        let mut tracker = Tracker::default();
        let at_work = |thinking, tool, tasks| HashMap::from([(AGENT, AtWork { thinking, tool, tasks, ..AtWork::default() })]);
        let changes = tracker.agents(at_work(true, None, 0), 0);
        assert!(changes.statuses[0].shown.thinking);
        assert_eq!(changes.statuses[0].shown.tool, None);
        assert_eq!(tracker.agents(at_work(true, None, 0), 1), Changes::default());
        // A tool use of its own is told as it begins, with its kind…
        let tools = tracker.agents(at_work(true, Some(ToolUse::Reading), 0), 2);
        let shown = &tools.statuses[0].shown;
        assert!(shown.thinking);
        assert_eq!(shown.tool, Some(ToolUse::Reading));
        // …as another kind follows it…
        let executing = tracker.agents(at_work(true, Some(ToolUse::Executing), 0), 3);
        assert_eq!(executing.statuses[0].shown.tool, Some(ToolUse::Executing));
        assert_eq!(tracker.agents(at_work(true, Some(ToolUse::Executing), 0), 4), Changes::default());
        // …and as it ends.
        let back = tracker.agents(at_work(true, None, 0), 5);
        assert!(back.statuses[0].shown.thinking);
        assert_eq!(back.statuses[0].shown.tool, None);
        // (Never a tool use outside a turn.)
        let tasks = tracker.agents(at_work(false, Some(ToolUse::Editing), 2), 6);
        let shown = &tasks.statuses[0].shown;
        assert_eq!((shown.thinking, shown.tool, shown.subagents), (false, None, 2));
        let idle = tracker.agents(HashMap::new(), 7);
        assert_eq!((idle.statuses[0].shown.thinking, idle.statuses[0].shown.subagents), (false, 0));
        assert_eq!(tracker.agents(HashMap::new(), 8), Changes::default());
        // A kind a page does not know (one open since before an update) reads as working.
        let new = serde_json::to_value(PartyStatus { tool: Some(ToolUse::Delegating), ..PartyStatus::of(CY) }).unwrap();
        assert_eq!(new["tool"], "delegating");
        let unknown: PartyStatus =
            serde_json::from_value(serde_json::json!({"user_id": AGENT, "presence": "online", "tool": "juggling"})).unwrap();
        assert_eq!(unknown.tool, Some(ToolUse::Working));
    }

    fn at_work(thinking: bool, tasks: u32) -> HashMap<Id, AtWork> {
        HashMap::from([(AGENT, AtWork { thinking, tasks, ..AtWork::default() })])
    }

    #[test]
    fn an_agent_is_online_while_its_turn_runs_and_offline_after() {
        let mut tracker = Tracker::default();
        // At rest, never online yet: offline, with nothing to say of when.
        assert_eq!(tracker.status(AGENT, CY, 0).presence, Presence::Offline);
        assert_eq!(tracker.status(AGENT, CY, 0).last_online, None);

        // A turn runs: online.
        let began = tracker.agents(at_work(true, 0), 1_000);
        assert_eq!(began.statuses[0].shown.presence, Presence::Online);
        assert!(began.left.is_empty());
        // However long it runs, it stays online.
        assert!(tracker.agents(at_work(true, 0), 1_000 + 2 * IDLE_AFTER).statuses.is_empty());

        // It ends with no subagent at work: offline at once, last online as its turn ended (just now), to be stored.
        let ended = tracker.agents(HashMap::new(), 1_000 + 2 * IDLE_AFTER + 1_000);
        assert_eq!(ended.statuses[0].shown.presence, Presence::Offline);
        assert_eq!(ended.statuses[0].shown.last_online, Some(1_000 + 2 * IDLE_AFTER + 1_000));
        assert_eq!(ended.left, vec![(AGENT, 1_000 + 2 * IDLE_AFTER + 1_000)]);
        // At rest, nothing more.
        assert_eq!(tracker.agents(HashMap::new(), 1_000 + 3 * IDLE_AFTER), Changes::default());
        assert_eq!(tracker.sweep(1_000 + 3 * IDLE_AFTER), Changes::default());
    }

    #[test]
    fn an_agent_with_subagents_at_work_is_online_then_idle() {
        let mut tracker = Tracker::default();
        tracker.agents(at_work(true, 0), 1_000);
        // Its turn ends while two subagents run: still online, for five minutes after its turn ended.
        let ended = tracker.agents(at_work(false, 2), 2_000);
        assert_eq!(ended.statuses[0].shown.presence, Presence::Online);
        assert_eq!(ended.statuses[0].shown.subagents, 2);
        assert!(ended.left.is_empty());
        assert!(tracker.sweep(2_000 + IDLE_AFTER - 1).statuses.is_empty());
        // Then idle, since its turn ended.
        let idle = tracker.sweep(2_000 + IDLE_AFTER);
        assert_eq!(idle.statuses[0].shown.presence, Presence::Idle);
        assert_eq!(idle.statuses[0].shown.last_active, Some(2_000));
        assert!(idle.left.is_empty());
        // A subagent ending changes only the count; the agent's own turn running puts it online again.
        let one = tracker.agents(at_work(false, 1), 2_000 + IDLE_AFTER + 1_000);
        assert_eq!((one.statuses[0].shown.presence, one.statuses[0].shown.subagents), (Presence::Idle, 1));
        let turn = tracker.agents(at_work(true, 1), 2_000 + IDLE_AFTER + 2_000);
        assert_eq!(turn.statuses[0].shown.presence, Presence::Online);
        assert_eq!(turn.statuses[0].shown.last_active, None);
        // Its turn ends again: idle five minutes later, since then.
        let turn_ended = 2_000 + IDLE_AFTER + 3_000;
        tracker.agents(at_work(false, 1), turn_ended);
        let idle = tracker.sweep(turn_ended + IDLE_AFTER);
        assert_eq!(idle.statuses[0].shown.last_active, Some(turn_ended));
        // Idle three hours, then its last subagent ends: offline, last online three hours ago (as its turn ended), as a
        // person idle as long who closes their page.
        let three_hours = 3 * 60 * 60 * 1000;
        let gone = tracker.agents(HashMap::new(), turn_ended + three_hours);
        assert_eq!(gone.statuses[0].shown.presence, Presence::Offline);
        assert_eq!(gone.statuses[0].shown.last_online, Some(turn_ended));
        assert_eq!(gone.statuses[0].shown.last_active, None);
        assert_eq!(gone.left, vec![(AGENT, turn_ended)]);
    }

    #[test]
    fn an_agent_with_a_job_in_the_background_is_online_and_says_what_it_does() {
        let mut tracker = Tracker::default();
        tracker.agents(at_work(true, 0), 1_000);
        // Its turn ends while a job of its builds: online, building, however long it takes.
        let building = HashMap::from([(AGENT, AtWork { jobs: Some(ToolUse::Building), ..AtWork::default() })]);
        let ended = tracker.agents(building.clone(), 2_000);
        let shown = &ended.statuses[0].shown;
        assert_eq!((shown.presence, shown.thinking, shown.tool), (Presence::Online, false, Some(ToolUse::Building)));
        tracker.agents(building, 2_000 + 2 * IDLE_AFTER);
        assert_eq!(tracker.status(AGENT, u(1), 2_000 + 2 * IDLE_AFTER).presence, Presence::Online);
        // A turn of its running meanwhile shows its own doing.
        let both = HashMap::from([(AGENT, AtWork { thinking: true, jobs: Some(ToolUse::Running), ..AtWork::default() })]);
        tracker.agents(both, 3_000 + 2 * IDLE_AFTER);
        assert_eq!(tracker.status(AGENT, u(1), 3_000 + 2 * IDLE_AFTER).tool, None);
        // The job ends with the turn: offline, last online then.
        let gone = tracker.agents(HashMap::new(), 4_000 + 2 * IDLE_AFTER);
        assert_eq!(gone.statuses[0].shown.presence, Presence::Offline);
        assert_eq!(gone.statuses[0].shown.last_online, Some(4_000 + 2 * IDLE_AFTER));
    }

    #[test]
    fn an_agent_waiting_for_a_place_shows_waiting_never_thinking() {
        let mut tracker = Tracker::default();
        let queued = HashMap::from([(AGENT, AtWork { thinking: true, queued: true, ..AtWork::default() })]);
        let changes = tracker.agents(queued, 1_000);
        let shown = &changes.statuses[0].shown;
        assert_eq!((shown.presence, shown.thinking, shown.queued), (Presence::Online, false, true));
        // Its place taken, it works: thinking, no longer waiting.
        let changes = tracker.agents(at_work(true, 0), 2_000);
        let shown = &changes.statuses[0].shown;
        assert_eq!((shown.thinking, shown.queued), (true, false));
    }

    #[test]
    fn an_agent_first_seen_with_only_subagents_had_a_turn_then() {
        // (A turn shorter than the second between two looks is missed; the subagents it started are not.)
        let mut tracker = Tracker::default();
        let seen = tracker.agents(at_work(false, 1), 5_000);
        assert_eq!(seen.statuses[0].shown.presence, Presence::Online);
        assert_eq!(tracker.sweep(5_000 + IDLE_AFTER).statuses[0].shown.last_active, Some(5_000));
        // Its subagent ending later leaves it last online then.
        assert_eq!(tracker.agents(HashMap::new(), 9_000 + IDLE_AFTER).left, vec![(AGENT, 5_000)]);
    }

    #[test]
    fn an_agent_writing_is_online_and_its_last_online_outlasts_a_restart() {
        let mut tracker = Tracker::default();
        // As stored, from before the restart.
        tracker.remember([(AGENT, 500)]);
        assert_eq!(tracker.status(AGENT, CY, 1_000).last_online, Some(500));
        // Writing through its draft as its turn ends: online while it shows.
        tracker.agents(at_work(true, 0), 1_000);
        tracker.activity(typing(AGENT, c(7)), true, members(), 1_500);
        let turn_over = tracker.agents(HashMap::new(), 2_000);
        assert_eq!(turn_over.statuses[0].shown.presence, Presence::Online);
        assert!(turn_over.left.is_empty());
        // It lapses after the turn ended: offline, last online as it lapsed, the later of the two.
        let lapsed = tracker.sweep(1_500 + ACTIVITY_LASTS);
        assert_eq!(lapsed.statuses[0].shown.presence, Presence::Offline);
        assert_eq!(lapsed.statuses[0].shown.last_online, Some(1_500 + ACTIVITY_LASTS));
        assert_eq!(lapsed.left, vec![(AGENT, 1_500 + ACTIVITY_LASTS)]);

        // Writing that ends before its turn does: last online as the turn ended.
        tracker.agents(at_work(true, 0), 20_000);
        tracker.activity(typing(AGENT, c(7)), true, members(), 21_000);
        tracker.activity(typing(AGENT, c(7)), false, members(), 22_000);
        assert_eq!(tracker.agents(HashMap::new(), 25_000).left, vec![(AGENT, 25_000)]);
    }

    #[test]
    fn an_agents_writing_lapses_and_its_step_shows_again() {
        let mut tracker = Tracker::default();
        let lasts = crate::drafts::TYPING_LASTS;
        let reading = HashMap::from([(AGENT, AtWork { thinking: true, tool: Some(ToolUse::Reading), ..AtWork::default() })]);
        tracker.agents(reading, 1_000);
        // Its draft changed, twice: writing shows first, as long after the last change as a person's.
        tracker.activity_for(typing(AGENT, c(7)), true, members(), 2_000, lasts);
        tracker.activity_for(typing(AGENT, c(7)), true, members(), 3_000, lasts);
        assert_eq!(tracker.status(AGENT, CY, 3_000).activity, Some(Activity::Typing));
        assert!(tracker.sweep(2_000 + lasts).statuses.is_empty());
        // Untouched since, it lapses while its turn goes on: what its turn does shows again.
        let lapsed = tracker.sweep(3_000 + lasts);
        assert_eq!(lapsed.statuses[0].shown.activity, None);
        assert_eq!(lapsed.statuses[0].shown.tool, Some(ToolUse::Reading));
    }

    #[test]
    fn what_to_keep_should_the_server_stop() {
        let mut tracker = Tracker::default();
        tracker.connect(1, CY, Device::Laptop, 1_000);
        tracker.used(1, 2_000);
        tracker.agents(at_work(true, 1), 3_000);
        // When each was last active: a person's last use; an agent's now, while its turn runs.
        let kept: HashSet<(Id, Timestamp)> = tracker.to_keep(4_000).into_iter().collect();
        assert_eq!(kept, [(CY, 2_000), (AGENT, 4_000)].into());
        // Its turn over, its subagent still at work: when its turn ended.
        tracker.agents(at_work(false, 1), 5_000);
        let kept: HashSet<(Id, Timestamp)> = tracker.to_keep(9_000).into_iter().collect();
        assert_eq!(kept, [(CY, 2_000), (AGENT, 5_000)].into());
    }

    fn person(id: Id) -> Party {
        Party { id, agent: false, agents: false }
    }

    fn agent(id: Id) -> Party {
        Party { id, agent: true, agents: false }
    }

    /// An agent, written to by another agent.
    fn fellow(id: Id) -> Party {
        Party { id, agent: true, agents: true }
    }

    #[test]
    fn to_whom_someone_writes_for_each_viewer() {
        // To the viewer, in their direct conversation; to an agent who is not the viewer; else to others.
        assert_eq!(writing_to(&[person(ADA)], ADA, CY), WritingTo::You);
        assert_eq!(writing_to(&[person(ADA)], BO, CY), WritingTo::Others);
        assert_eq!(writing_to(&[agent(AGENT)], ADA, CY), WritingTo::Agent);
        // In a channel (no other party).
        assert_eq!(writing_to(&[], ADA, CY), WritingTo::Channel);
        // An agent looking, written to.
        assert_eq!(writing_to(&[agent(AGENT)], AGENT, CY), WritingTo::You);
        assert_eq!(writing_to(&[person(ADA)], AGENT, CY), WritingTo::Others);
        // In several places at once: to you first, then to an agent, then to others.
        let both = [person(ADA), agent(AGENT)];
        assert_eq!(writing_to(&both, ADA, CY), WritingTo::You);
        assert_eq!(writing_to(&both, AGENT, CY), WritingTo::You);
        assert_eq!(writing_to(&both, BO, CY), WritingTo::Agent);
        assert_eq!(writing_to(&[person(BO), person(ADA)], ADA, CY), WritingTo::You);
        assert_eq!(writing_to(&[person(BO), agent(ROBOT), agent(AGENT)], AGENT, CY), WritingTo::You);
        // In their notes to self: grinding for everyone else, writing for themselves.
        assert_eq!(writing_to(&[person(CY)], ADA, CY), WritingTo::Agent);
        assert_eq!(writing_to(&[person(CY)], AGENT, CY), WritingTo::Agent);
        assert_eq!(writing_to(&[person(CY)], CY, CY), WritingTo::You);
        // An agent writing to another agent: huddling for everyone else, written to for that agent.
        assert_eq!(writing_to(&[fellow(ROBOT)], ADA, AGENT), WritingTo::Agents);
        assert_eq!(writing_to(&[fellow(ROBOT)], ROBOT, AGENT), WritingTo::You);
        assert_eq!(writing_to(&[person(ADA), fellow(ROBOT)], ADA, AGENT), WritingTo::You);
    }

    fn conversation(kind: &str, members: &[Id]) -> Channel {
        let channel =
            serde_json::json!({ "id": c(7), "kind": kind, "name": "", "topic": "", "created_by": CY, "members": members });
        serde_json::from_value(channel).unwrap()
    }

    #[test]
    fn the_other_party_of_a_direct_conversation() {
        assert_eq!(other_member(&conversation("direct", &[CY, ADA]), CY), Some(ADA));
        assert_eq!(other_member(&conversation("direct", &[CY, ADA]), ADA), Some(CY));
        // Notes to self, a channel of two, and someone not in it: none.
        assert_eq!(other_member(&conversation("direct", &[CY]), CY), None);
        assert_eq!(other_member(&conversation("channel", &[CY, ADA]), CY), None);
        assert_eq!(other_member(&conversation("direct", &[CY, ADA]), BO), None);
        // Notes to self are the writer's own, and no one else's.
        assert!(own_notes(&conversation("direct", &[CY]), CY));
        assert!(!own_notes(&conversation("direct", &[CY]), ADA));
        assert!(!own_notes(&conversation("direct", &[CY, ADA]), CY));
        assert!(!own_notes(&conversation("channel", &[CY]), CY));
    }

    /// Typing in place `channel_id`, with its other party if it is a direct conversation.
    fn writes(tracker: &mut Tracker, user: Id, channel_id: Id, with: Option<Party>, active: bool) -> Changes {
        let audience = Audience { members: Arc::from(vec![user]), with };
        tracker.activity(typing(user, channel_id), active, audience, 1_000)
    }

    fn words(tracker: &Tracker, user: Id, viewer: Id) -> Option<WritingTo> {
        tracker.status(user, viewer, 1_000).writing_to
    }

    #[test]
    fn each_viewer_learns_only_to_whom() {
        let mut tracker = Tracker::default();
        tracker.connect(1, CY, Device::Laptop, 0);
        assert_eq!(words(&tracker, CY, ADA), None);

        // Cy writes to Ada: Ada is written to, everyone else sees him write to others.
        let changes = writes(&mut tracker, CY, c(10), Some(person(ADA)), true);
        assert_eq!(changes.statuses[0].seen_by(ADA).writing_to, Some(WritingTo::You));
        assert_eq!(changes.statuses[0].seen_by(BO).writing_to, Some(WritingTo::Others));
        // (What everyone is told the same way never says to whom.)
        assert_eq!(changes.statuses[0].shown.writing_to, None);
        assert_eq!(words(&tracker, CY, AGENT), Some(WritingTo::Others));

        // And to the agent at once: Ada still first, the agent written to, the others see him write to an agent.
        writes(&mut tracker, CY, c(11), Some(agent(AGENT)), true);
        assert_eq!(words(&tracker, CY, ADA), Some(WritingTo::You));
        assert_eq!(words(&tracker, CY, AGENT), Some(WritingTo::You));
        assert_eq!(words(&tracker, CY, BO), Some(WritingTo::Agent));

        // In a channel only: a channel, for all.
        writes(&mut tracker, CY, c(10), None, false);
        writes(&mut tracker, CY, c(11), None, false);
        let changes = writes(&mut tracker, CY, c(12), None, true);
        for viewer in [ADA, AGENT, BO] {
            assert_eq!(changes.statuses[0].seen_by(viewer).writing_to, Some(WritingTo::Channel));
        }
        // Recording somewhere shows before writing, and says for whom it records, not to whom he writes: here, in a
        // channel.
        writes(&mut tracker, CY, c(10), Some(person(ADA)), true);
        let recording = PlaceActivity { activity: Activity::Recording, ..typing(CY, c(13)) };
        tracker.activity(recording, true, members(), 1_000);
        assert_eq!(tracker.status(CY, ADA, 1_000).activity, Some(Activity::Recording));
        assert_eq!(words(&tracker, CY, ADA), Some(WritingTo::Channel));
        // Recording for an agent, or attaching a file for it: for an agent, as writing to it.
        tracker.activity(recording, false, members(), 1_000);
        let for_agent = Audience { members: Arc::from(vec![CY, AGENT]), with: Some(agent(AGENT)) };
        let recording = PlaceActivity { activity: Activity::Recording, ..typing(CY, c(11)) };
        tracker.activity(recording, true, for_agent.clone(), 1_000);
        assert_eq!(words(&tracker, CY, BO), Some(WritingTo::Agent));
        assert_eq!(words(&tracker, CY, AGENT), Some(WritingTo::You));
        tracker.activity(recording, false, for_agent.clone(), 1_000);
        let attaching = PlaceActivity { activity: Activity::Attaching, ..typing(CY, c(11)) };
        tracker.activity(attaching, true, for_agent, 1_000);
        assert_eq!(tracker.status(CY, BO, 1_000).activity, Some(Activity::Attaching));
        assert_eq!(words(&tracker, CY, BO), Some(WritingTo::Agent));
    }

    #[test]
    fn an_agent_writes_through_its_draft_like_anyone() {
        let mut tracker = Tracker::default();
        // To another agent: huddling for people, written to for that agent.
        writes(&mut tracker, AGENT, c(20), Some(fellow(ROBOT)), true);
        assert_eq!(words(&tracker, AGENT, CY), Some(WritingTo::Agents));
        assert_eq!(words(&tracker, AGENT, ROBOT), Some(WritingTo::You));
        // To Cy instead: written to for him, to others for Ada and the other agent.
        writes(&mut tracker, AGENT, c(20), None, false);
        writes(&mut tracker, AGENT, c(21), Some(person(CY)), true);
        assert_eq!(words(&tracker, AGENT, CY), Some(WritingTo::You));
        assert_eq!(words(&tracker, AGENT, ADA), Some(WritingTo::Others));
        assert_eq!(words(&tracker, AGENT, ROBOT), Some(WritingTo::Others));
    }

    #[test]
    fn moving_elsewhere_is_a_change_to_tell() {
        // Writing to Ada, then to Bo as well, then to Bo only: writing all along, but Ada and Bo each see it change.
        let mut tracker = Tracker::default();
        writes(&mut tracker, CY, c(10), Some(person(ADA)), true);
        let changes = writes(&mut tracker, CY, c(14), Some(person(BO)), true);
        assert_eq!(changes.statuses.len(), 1);
        assert_eq!(changes.statuses[0].seen_by(BO).writing_to, Some(WritingTo::You));
        let changes = writes(&mut tracker, CY, c(10), None, false);
        assert_eq!(changes.statuses.len(), 1);
        assert_eq!(changes.statuses[0].shown.activity, Some(Activity::Typing));
        assert_eq!(changes.statuses[0].seen_by(ADA).writing_to, Some(WritingTo::Others));
        assert_eq!(changes.statuses[0].seen_by(BO).writing_to, Some(WritingTo::You));
    }

    #[test]
    fn present_is_who_has_it_in_front_of_them() {
        let mut tracker = Tracker::default();
        tracker.connect(1, CY, Device::Laptop, 0);
        tracker.connect(2, ADA, Device::Laptop, 0);
        tracker.visible(2, false, 1);
        assert_eq!(tracker.present(), HashSet::from([CY]));
    }

    #[tokio::test]
    async fn last_online_is_stored() {
        let folder = std::env::temp_dir().join(format!("polybius-presence-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let db = Db::open(&folder.join("workspace.db").to_string_lossy()).await.unwrap();
        {
            let conn = db.conn().await;
            conn.execute("INSERT INTO users (id, username, display_name, created_at) VALUES (?1, 'cy', 'Cy', 0)", [u(1)])
                .await
                .unwrap();
        }
        assert!(stored(&db).await.is_empty());
        store(&db, &[(u(1), 5_000)]).await;
        store(&db, &[(u(1), 4_000)]).await;
        assert_eq!(stored(&db).await, vec![(u(1), 5_000)]);
        drop(db);
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
